//! 保存先の振り分け。
//!
//! 「挿絵（うごイラ含む）のバイナリだけ S3 互換ストレージへ、それ以外は
//! 構造化ストア（D1 / SQLite / FS）へ」という決定を 1 箇所に閉じ込める。
//! 判定はキーの形だけを見るので、どの実装を挿しても同じ規則で動く。
//!
//! 挿絵かどうかの判定は **キーの末尾 2 セグメントが `挿絵/<file>`** かどうかで
//! 行う。小説ディレクトリ名が偶然 `挿絵` の場合（`novels/<site>/挿絵/本文/1.yaml`）
//! を挿絵と誤判定しないためで、`本文/` などが続くキーは必ず構造化ストア側に残る。

use std::sync::Arc;

use super::{
    AssetStore, AssetStream, ObjectKey, ObjectListPage, ObjectListRequest, ObjectMetadata,
    ObjectPrefix, ObjectStore, PlatformFuture,
    ObjectUpdateResult, SmallObjectMutator,
    ObjectFingerprint, ObjectFingerprintMismatch,
};
use crate::error::{NarouError, Result};

/// 挿絵のバイナリを置くディレクトリ名（narou.rb 互換のレイアウト）。
pub const ILLUSTRATION_SEGMENT: &str = "挿絵";

/// 挿絵として保存される拡張子（うごイラの APNG を含む）。
///
/// 小説ディレクトリ名が `挿絵` の場合（`novels/<site>/挿絵/toc.yaml`）を
/// 挿絵と誤判定しないため、末尾セグメントの拡張子まで見る。
const ILLUSTRATION_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "bmp", "apng", "avif", "tif", "tiff",
];

/// 挿絵（うごイラの APNG を含む）のキーか。
///
/// `.narou-transfer/`・`.narou-staging/` 以下の内部メタデータ (refs の JSON
/// など) は挿絵キーの末尾と同じ形をしているが挿絵ではないので除く。
/// 除かないと移行の突き合わせ対象に混入し、内部ファイルが S3 に無いことを
/// 偽の失敗として報告する (issue #64)。
pub fn is_illustration_key(key: &ObjectKey) -> bool {
    if super::staging::is_reserved_key(key) {
        return false;
    }
    let mut segments = key.as_ref().rsplit('/');
    let Some(file) = segments.next() else {
        return false;
    };
    if segments.next() != Some(ILLUSTRATION_SEGMENT) {
        return false;
    }
    let extension = file
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase());
    extension.is_some_and(|extension| ILLUSTRATION_EXTENSIONS.contains(&extension.as_str()))
}

/// Reserved staging and generated outputs always belong to the large tier.
pub fn is_large_asset_key(key: &ObjectKey) -> bool {
    is_illustration_key(key)
        || super::staging::is_reserved_key(key)
        || key.as_ref().starts_with("generated/")
}

/// 挿絵ディレクトリを指す一覧プレフィックスか。
///
/// 一覧は `<小説プレフィックス>/挿絵` の形だけを挿絵側へ回す。小説ディレクトリ
/// 名が `挿絵` の場合（`novels/<site>/挿絵` を一覧する）は構造化ストア側に
/// 残るよう、セグメント数でも区別する。
fn is_illustration_prefix(prefix: &ObjectPrefix) -> bool {
    let trimmed = prefix.as_ref().trim_end_matches('/');
    // dedup プール (`illustrations/` 以下) も挿絵側へ回す。
    if trimmed.starts_with("illustrations/") || trimmed.starts_with(super::staging::STAGING_PREFIX.trim_end_matches('/'))
        || trimmed.starts_with("generated/") {
        return true;
    }
    let segments: Vec<&str> = trimmed.split('/').collect();
    segments.last() == Some(&ILLUSTRATION_SEGMENT) && segments.len() >= 4
}

#[derive(Clone)]
struct StorePair {
    objects: Arc<dyn ObjectStore>,
    assets: Arc<dyn AssetStore>,
}

/// 挿絵だけ別のストアへ流すルーター。
///
/// 挿絵の読み書きは `AssetStore`（ストリーム）、制御オブジェクトは
/// `ObjectStore`（bounded read/write）という使い分けはそのまま保たれる。
#[derive(Clone)]
pub struct SplitStore {
    primary: StorePair,
    illustrations: StorePair,
    staging: StorePair,
}

impl SplitStore {
    pub fn new(
        primary: (Arc<dyn ObjectStore>, Arc<dyn AssetStore>),
        illustrations: (Arc<dyn ObjectStore>, Arc<dyn AssetStore>),
    ) -> Self {
        Self {
            staging: StorePair { objects: illustrations.0.clone(), assets: illustrations.1.clone() },
            primary: StorePair {
                objects: primary.0,
                assets: primary.1,
            },
            illustrations: StorePair {
                objects: illustrations.0,
                assets: illustrations.1,
            },
        }
    }

    /// Staging can use S3 even when illustrations intentionally remain in D1.
    pub fn with_staging(mut self, stores: (Arc<dyn ObjectStore>, Arc<dyn AssetStore>)) -> Self {
        self.staging = StorePair { objects: stores.0, assets: stores.1 };
        self
    }

    /// 振り分け無し（両方を同じ実装にする）。
    pub fn single(objects: Arc<dyn ObjectStore>, assets: Arc<dyn AssetStore>) -> Self {
        let pair = (objects, assets);
        Self::new(pair.clone(), pair)
    }

    fn pair_for(&self, key: &ObjectKey) -> &StorePair {
        if super::staging::is_reserved_key(key) {
            &self.staging
        } else if is_large_asset_key(key) {
            &self.illustrations
        } else {
            &self.primary
        }
    }

    fn pair_for_prefix(&self, prefix: &ObjectPrefix) -> &StorePair {
        if prefix.as_ref().starts_with(super::staging::STAGING_PREFIX.trim_end_matches('/')) || prefix.as_ref().starts_with(super::transfer_stage::TRANSFER_PREFIX.trim_end_matches('/')) {
            &self.staging
        } else if is_illustration_prefix(prefix) {
            &self.illustrations
        } else {
            &self.primary
        }
    }
}

impl ObjectStore for SplitStore {
    // Both backends must enforce the same gate authority. Never separate the
    // closed-owner check from the deletion that it authorizes.
    fn delete_closed<'a>(&'a self,prefix:&'a ObjectPrefix,owner:&'a str,epoch:u64,key:&'a ObjectKey)->PlatformFuture<'a,Result<()>>{self.pair_for(key).objects.delete_closed(prefix,owner,epoch,key)}
    fn delete_closed_many<'a>(&'a self,prefix:&'a ObjectPrefix,owner:&'a str,epoch:u64,keys:&'a [ObjectKey])->PlatformFuture<'a,Result<()>>{Box::pin(async move{
        let mut remaining=keys;
        while let Some(first)=remaining.first(){
            let pair=self.pair_for(first);
            let count=remaining.iter().take_while(|key|std::ptr::eq(self.pair_for(key),pair)).count();
            let (batch,tail)=remaining.split_at(count);
            pair.objects.delete_closed_many(prefix,owner,epoch,batch).await?;
            remaining=tail;
        }
        Ok(())
    })}
    fn retire_legacy<'a>(&'a self,logical:&'a ObjectKey,pool:&'a ObjectKey,size:u64,sha:&'a str)->PlatformFuture<'a,Result<()>>{self.pair_for(logical).objects.retire_legacy(logical,pool,size,sha)}
    fn retire_legacy_guarded<'a>(&'a self,fence:&'a super::WriteFence,logical:&'a ObjectKey,pool:&'a ObjectKey,size:u64,sha:&'a str)->PlatformFuture<'a,Result<()>>{self.pair_for(logical).objects.retire_legacy_guarded(fence,logical,pool,size,sha)}
    fn update_small_guarded<'a,'data:'a>(&'a self,fence:&'a super::WriteFence,key:&'a ObjectKey,mutate:&'a mut SmallObjectMutator<'data>)->PlatformFuture<'a,Result<ObjectUpdateResult>>{self.pair_for(key).objects.update_small_guarded(fence,key,mutate)}
    fn access_fence(&self) -> Option<&dyn super::NovelAccessFence> { self.primary.objects.access_fence() }
    fn pinned_digests<'a>(&'a self, keys: &'a [ObjectKey]) -> PlatformFuture<'a, Result<Vec<Option<[u8; 32]>>>> {
        Box::pin(async move {
            let mut out = Vec::with_capacity(keys.len());
            let mut index = 0usize;
            while index < keys.len() {
                let side = &self.pair_for(&keys[index]).objects;
                let mut end = index + 1;
                while end < keys.len() && Arc::ptr_eq(&self.pair_for(&keys[end]).objects, side) { end += 1; }
                out.extend(side.pinned_digests(&keys[index..end]).await?);
                index = end;
            }
            Ok(out)
        })
    }
    /// Route to the side that owns `key`; only the Fs-backed side yields a
    /// real file (remote illustrations return `None` → snapshot copies them).
    fn native_source_path(&self, key: &ObjectKey) -> Option<std::path::PathBuf> {
        self.pair_for(key).objects.native_source_path(key)
    }
    fn read_stream_leased<'a>(&'a self, prefix: &'a ObjectPrefix, lease: &'a super::GateLease, key: &'a ObjectKey, range: std::ops::Range<u64>) -> PlatformFuture<'a, Result<Option<AssetStream>>> {
        let pair = self.pair_for(key);
        if Arc::ptr_eq(&pair.objects, &self.primary.objects) { return pair.objects.read_stream_leased(prefix,lease,key,range); }
        Box::pin(async move {
            let access = self.access_fence().ok_or_else(|| NarouError::Platform("missing metadata access fence".into()))?;
            access.renew_reader(prefix,lease,super::READER_LEASE_SECS).await?;
            let stream=pair.assets.read_stream_range(key,range).await?;access.renew_reader(prefix,lease,super::READER_LEASE_SECS).await?;Ok(stream)
        })
    }
    /// 保存先 (primary / 挿絵 / staging) ごとに連続 run へ分けて各持ち側の
    /// まとめ読みへ委譲し、入力順の接頭辞として併合する。片側がバイト上限で
    /// 打ち切った場合は以降を読まず、全体が接頭辞に収まるようにする。
    fn read_small_leased_many<'a>(&'a self, prefix: &'a ObjectPrefix, lease: &'a super::GateLease, keys: &'a [ObjectKey], max_bytes: u64) -> PlatformFuture<'a, Result<Vec<Option<Vec<u8>>>>> {
        Box::pin(async move {
            let mut out: Vec<Option<Vec<u8>>> = Vec::with_capacity(keys.len());
            let mut total = 0u64;
            let mut index = 0usize;
            while index < keys.len() {
                let side = &self.pair_for(&keys[index]).objects;
                let mut end = index + 1;
                while end < keys.len() && Arc::ptr_eq(&self.pair_for(&keys[end]).objects, side) { end += 1; }
                let remaining = max_bytes.saturating_sub(total);
                if remaining == 0 { break; }
                let read = side.read_small_leased_many(prefix, lease, &keys[index..end], remaining).await?;
                let got = read.len();
                total = total.saturating_add(read.iter().map(|object| object.as_ref().map_or(0, |bytes| bytes.len() as u64)).sum::<u64>());
                out.extend(read);
                if got < end - index { break; }
                index = end;
            }
            Ok(out)
        })
    }
    fn write_small_guarded<'a>(&'a self, fence: &'a super::WriteFence, key: &'a ObjectKey, data: Vec<u8>) -> PlatformFuture<'a, Result<()>> {
        self.pair_for(key).objects.write_small_guarded(fence,key,data)
    }
    fn delete_guarded<'a>(&'a self, fence: &'a super::WriteFence, key: &'a ObjectKey) -> PlatformFuture<'a, Result<()>> {
        self.pair_for(key).objects.delete_guarded(fence,key)
    }

    fn stat<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<Option<ObjectMetadata>>> {
        self.pair_for(key).objects.stat(key)
    }

    fn exists<'a>(&'a self, key: &'a ObjectKey) -> PlatformFuture<'a, Result<bool>> {
        self.pair_for(key).objects.exists(key)
    }

    fn read_small<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<Option<Vec<u8>>>> {
        self.pair_for(key).objects.read_small(key)
    }

    fn verify_fingerprints<'a, 'input: 'a>(
        &'a self,
        fingerprints: &'input [ObjectFingerprint],
        reader: &'a mut dyn super::ObjectFingerprintReader,
    ) -> PlatformFuture<'a, Result<Option<ObjectFingerprintMismatch<'input>>>> {
        Box::pin(async move {
            let mut remaining = fingerprints;
            while let Some(first) = remaining.first() {
                let store = &self.pair_for(&first.key).objects;
                let count = remaining.iter().take_while(|fingerprint| {
                    Arc::ptr_eq(store, &self.pair_for(&fingerprint.key).objects)
                }).count();
                if let Some(mismatch) = store.verify_fingerprints(&remaining[..count], reader).await? {
                    return Ok(Some(mismatch));
                }
                remaining = &remaining[count..];
            }
            Ok(None)
        })
    }

    fn write_small<'a>(
        &'a self,
        key: &'a ObjectKey,
        data: Vec<u8>,
    ) -> PlatformFuture<'a, Result<()>> {
        self.pair_for(key).objects.write_small(key, data)
    }

    fn update_small<'a, 'data: 'a>(
        &'a self,
        key: &'a ObjectKey,
        mutate: &'a mut SmallObjectMutator<'data>,
    ) -> PlatformFuture<'a, Result<ObjectUpdateResult>> {
        self.pair_for(key).objects.update_small(key, mutate)
    }

    fn delete<'a>(&'a self, key: &'a ObjectKey) -> PlatformFuture<'a, Result<()>> {
        self.pair_for(key).objects.delete(key)
    }

    fn list_page<'a>(
        &'a self,
        request: &'a ObjectListRequest,
    ) -> PlatformFuture<'a, Result<ObjectListPage>> {
        self.pair_for_prefix(&request.prefix)
            .objects
            .list_page(request)
    }

    #[cfg(feature = "native-runtime")]
    fn list_for_native_operation<'a>(&'a self, request: &'a ObjectListRequest) -> PlatformFuture<'a, Result<ObjectListPage>> {
        self.pair_for_prefix(&request.prefix).objects.list_for_native_operation(request)
    }
}

impl AssetStore for SplitStore {
    fn legacy_etag<'a>(&'a self,logical:&'a ObjectKey)->PlatformFuture<'a,Result<Option<String>>>{self.pair_for(logical).assets.legacy_etag(logical)}
    fn delete_legacy_if_match<'a>(&'a self,logical:&'a ObjectKey,pool:&'a ObjectKey,etag:&'a str)->PlatformFuture<'a,Result<()>>{self.pair_for(logical).assets.delete_legacy_if_match(logical,pool,etag)}
    fn write_stream_guarded<'a>(&'a self, fence: &'a super::WriteFence, key: &'a ObjectKey, stream: AssetStream) -> PlatformFuture<'a, Result<()>> {
        self.pair_for(key).assets.write_stream_guarded(fence,key,stream)
    }

    fn stat<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<Option<ObjectMetadata>>> {
        self.pair_for(key).assets.stat(key)
    }

    fn read_stream<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<Option<AssetStream>>> {
        self.pair_for(key).assets.read_stream(key)
    }

    fn read_range<'a>(
        &'a self, key: &'a ObjectKey, range: std::ops::Range<u64>,
    ) -> PlatformFuture<'a, Result<Option<Vec<u8>>>> {
        self.pair_for(key).assets.read_range(key, range)
    }

    fn read_stream_range<'a>(&'a self, key: &'a ObjectKey, range: std::ops::Range<u64>) -> PlatformFuture<'a, Result<Option<AssetStream>>> {
        self.pair_for(key).assets.read_stream_range(key, range)
    }

    fn write_stream_once<'a>(&'a self, key: &'a ObjectKey, stream: AssetStream, size: u64, sha256: &'a str) -> PlatformFuture<'a, Result<super::WriteOnce>> {
        self.pair_for(key).assets.write_stream_once(key, stream, size, sha256)
    }

    fn stage_stream<'a>(&'a self, stream: AssetStream) -> PlatformFuture<'a, Result<super::staging::StagedAsset>> {
        self.staging.assets.stage_stream(stream)
    }

    fn write_stream<'a>(
        &'a self,
        key: &'a ObjectKey,
        stream: AssetStream,
    ) -> PlatformFuture<'a, Result<()>> {
        self.pair_for(key).assets.write_stream(key, stream)
    }

    fn delete<'a>(&'a self, key: &'a ObjectKey) -> PlatformFuture<'a, Result<()>> {
        self.pair_for(key).assets.delete(key)
    }

    fn copy<'a>(
        &'a self,
        source: &'a ObjectKey,
        destination: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<()>> {
        let source_store = &self.pair_for(source).assets;
        let destination_store = &self.pair_for(destination).assets;
        if Arc::ptr_eq(source_store, destination_store) {
            return source_store.copy(source, destination);
        }
        Box::pin(async move {
            let stream = source_store.read_stream(source).await?
                .ok_or_else(|| NarouError::NotFound(source.to_string()))?;
            destination_store.write_stream(destination, stream).await
        })
    }

    fn move_or_copy<'a>(
        &'a self,
        source: &'a ObjectKey,
        destination: &'a ObjectKey,
    ) -> PlatformFuture<'a, Result<()>> {
        Box::pin(async move {
            AssetStore::copy(self, source, destination).await?;
            AssetStore::delete(self, source).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::mocks::MemoryObjectStore;

    fn key(value: &str) -> ObjectKey {
        ObjectKey::try_new(value).unwrap()
    }

    fn prefix(value: &str) -> ObjectPrefix {
        ObjectPrefix::new(value).unwrap()
    }

    #[test]
    fn illustration_keys_are_the_ones_under_the_illustration_directory() {
        assert!(is_illustration_key(&key("novels/site/title/挿絵/0001.jpg")));
        assert!(is_illustration_key(&key(
            "novels/site/title/挿絵/0001.apng"
        )));
        // 小説ディレクトリ名が `挿絵` でも、本文や目次は挿絵ではない。
        assert!(!is_illustration_key(&key("novels/site/挿絵/本文/1 x.yaml")));
        assert!(!is_illustration_key(&key("novels/site/挿絵/toc.yaml")));
        // 挿絵の索引 (`.illustration_cache.yaml`) はメタデータなので残る。
        assert!(!is_illustration_key(&key(
            "novels/site/title/illustration_cache.yaml"
        )));
    }

    #[test]
    fn reserved_namespace_keys_are_not_illustrations() {
        // `.narou-transfer/.refs/` の JSON は挿絵キーと同じ末尾だが挿絵では
        // ない (issue #64: 移行の突き合わせに混入して偽の missing を出した)。
        assert!(!is_illustration_key(&key(
            ".narou-transfer/.refs/novels/site/title/挿絵/0001.jpg"
        )));
        assert!(!is_illustration_key(&key(
            ".narou-transfer/.proof/novels/site/title/挿絵/0001.png"
        )));
        assert!(!is_illustration_key(&key(
            ".narou-staging/x/挿絵/0001.apng"
        )));
        assert!(is_illustration_key(&key("novels/site/title/挿絵/0001.jpg")));
    }

    #[test]
    fn listing_prefix_routing_matches_the_storage_rule() {
        assert!(is_illustration_prefix(&prefix("novels/site/title/挿絵")));
        assert!(is_illustration_prefix(&prefix(
            "novels/site/sub/title/挿絵"
        )));
        // 小説ディレクトリ名が `挿絵` の一覧 (novels/<site>/挿絵) は構造化側。
        assert!(!is_illustration_prefix(&prefix("novels/site/挿絵")));
        assert!(!is_illustration_prefix(&prefix("novels/site/title")));
    }

    /// 書き込みが振り分けられ、読み出しも同じ側から返ること。
    #[test]
    fn writes_and_reads_follow_the_route() {
        futures::executor::block_on(async {
            let primary = Arc::new(MemoryObjectStore::new());
            let illustrations = Arc::new(MemoryObjectStore::new());
            let store = SplitStore::new(
                (primary.clone(), primary.clone()),
                (illustrations.clone(), illustrations.clone()),
            );

            let section = key("novels/site/title/本文/1 x.yaml");
            let picture = key("novels/site/title/挿絵/0001.jpg");
            store
                .write_small(&section, b"section".to_vec())
                .await
                .unwrap();
            store
                .write_small(&picture, b"picture".to_vec())
                .await
                .unwrap();

            assert!(primary.read_small(&section).await.unwrap().is_some());
            assert!(primary.read_small(&picture).await.unwrap().is_none());
            assert!(
                illustrations
                    .read_small(&picture)
                    .await
                    .unwrap()
                    .is_some()
            );
            assert!(
                illustrations
                    .read_small(&section)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                store.read_small(&picture).await.unwrap().unwrap(),
                b"picture".to_vec()
            );

            // 一覧も挿絵だけ別ストアから返る。
            let page = store
                .list_page(&ObjectListRequest::new(
                    prefix("novels/site/title/挿絵"),
                    10.try_into().unwrap(),
                ))
                .await
                .unwrap();
            assert_eq!(page.objects.len(), 1);
            assert_eq!(page.objects[0].key, picture);

            let page = store
                .list_page(&ObjectListRequest::new(
                    prefix("novels/site/title"),
                    10.try_into().unwrap(),
                ))
                .await
                .unwrap();
            assert_eq!(page.objects.len(), 1);
            assert_eq!(page.objects[0].key, section);

            // Cross-tier publication streams to the destination adapter.
            store.copy(&section, &picture).await.unwrap();
            assert_eq!(illustrations.read_small(&picture).await.unwrap().unwrap(), b"section");
        });
    }

    #[test]
    fn reserved_stages_use_the_explicit_large_tier_and_publish_cross_store() {
        futures::executor::block_on(async {
            let primary = Arc::new(MemoryObjectStore::new());
            let illustrations = Arc::new(MemoryObjectStore::new());
            let stages = Arc::new(MemoryObjectStore::new());
            let store = SplitStore::new((primary.clone(), primary.clone()),
                (illustrations.clone(), illustrations.clone()))
                .with_staging((stages.clone(), stages.clone()));
            let stage = store.stage_stream(Box::pin(futures::stream::iter([
                Ok(b"abc".to_vec()), Ok(b"def".to_vec()),
            ]))).await.unwrap();
            assert_eq!(stage.size, 6);
            assert_eq!(stage.sha256, "bef57ec7f53a6d40beb640a780a639c83bc29ac8a9816f1fc6c5c6dcd93c4721");
            assert!(primary.is_empty());
            assert!(illustrations.is_empty());
            assert_eq!(store.read_range(&stage.key, 2..5).await.unwrap().unwrap(), b"cde");
            let destination = key("novels/site/title/novel.txt");
            store.copy(&stage.key, &destination).await.unwrap();
            assert_eq!(primary.read_small(&destination).await.unwrap().unwrap(), b"abcdef");
            AssetStore::delete(&store, &stage.key).await.unwrap();
            assert!(stages.is_empty());
        });
    }
}
