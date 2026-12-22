//! Pull-driven ZIP encoding with working-set admission before metadata growth.
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
#[cfg(test)]
use std::pin::Pin;
#[cfg(test)]
use std::task::{Context, Poll};

use async_zip::{Compression, ZipEntryBuilder, base::write::ZipFileWriter};
use futures::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use sha2::{Digest, Sha256};

use super::archive::validate_relative_path;
use super::memory::{MetadataBudget, allocation_limit, default_limit};
use super::{ArchiveFile, ArchiveManifest, ArchiveNovel, FORMAT_VERSION, MANIFEST_PATH,
    MAX_ENTRIES, MAX_MANIFEST_BYTES, MAX_NOVELS, Result, TransferError};

/// A salted digest set backed only by explicitly admitted Vec allocations.
/// Tracking occupied slots makes per-novel clear proportional to that novel,
/// not to a previous novel's largest table. No opaque HashSet allocation occurs.
#[derive(Default)]
struct PathIndex {
    slots: Vec<Option<([u8; 32], u64)>>, occupied: Vec<usize>, hasher: RandomState,
}
impl PathIndex {
    fn slot(&self, slots: &[Option<([u8; 32], u64)>], key: &[u8; 32]) -> usize {
        let mut index = self.hasher.hash_one(key) as usize & (slots.len() - 1);
        while slots[index].is_some_and(|value| value.0 != *key) { index = (index + 1) & (slots.len() - 1); }
        index
    }
    fn contains(&self, key: &[u8; 32]) -> bool {
        !self.slots.is_empty() && self.slots[self.slot(&self.slots, key)].is_some()
    }
    fn get(&self, key: &[u8; 32]) -> Option<u64> {
        if self.slots.is_empty() { return None; }
        self.slots[self.slot(&self.slots, key)].map(|value| value.1)
    }
    fn insert(&mut self, key: [u8; 32], memory: &mut MetadataBudget) -> Result<bool> {
        Ok(self.insert_sized(key, 0, memory)?.is_none())
    }
    fn insert_sized(&mut self, key: [u8; 32], size: u64, memory: &mut MetadataBudget) -> Result<Option<u64>> {
        if let Some(existing) = self.get(&key) { return Ok(Some(existing)); }
        memory.reserve(&mut self.occupied, 1)?;
        if self.slots.is_empty() || (self.occupied.len() + 1) * 8 > self.slots.len() * 7 {
            let length = self.slots.len().checked_mul(2).ok_or_else(allocation_limit)?.max(8);
            let mut slots = Vec::new();
            memory.reserve(&mut slots, length)?;
            slots.resize(length, None);
            for position in 0..self.occupied.len() {
                let old = self.occupied[position];
                let value = self.slots[old].take().expect("occupied path slot");
                let new = self.slot(&slots, &value.0);
                slots[new] = Some(value);
                self.occupied[position] = new;
            }
            memory.release(&self.slots);
            self.slots = slots;
        }
        let index = self.slot(&self.slots, &key);
        self.slots[index] = Some((key, size));
        self.occupied.push(index);
        Ok(None)
    }
    fn clear(&mut self) {
        for index in self.occupied.drain(..) { self.slots[index] = None; }
    }
}

/// Where one logical file's bytes go in the ZIP. `BlobDuplicate` carries the
/// size of the first stored blob with the same digest: the reader is still
/// consumed and hashed, but no second ZIP entry is written.
enum EntryDest {
    Novel,
    Blob(String),
    BlobDuplicate(u64),
}

fn digest_bytes(hex: &str) -> [u8; 32] {
    let mut digest = [0u8; 32];
    for (slot, pair) in digest.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *slot = pair.iter().fold(0u8, |value, byte| value * 16 + (*byte as char).to_digit(16).unwrap_or(0) as u8);
    }
    digest
}

/// Sink writes are awaited within every entry. Wasm's metadata admission covers
/// the retained manifest, the ZIP writer's duplicate filenames/record capacity,
/// and the path/blob indices, including old+new storage during growth. Native retains
/// its existing format limits instead of receiving a new heap limit.
pub struct AsyncArchiveStream<W: AsyncWrite + Unpin> {
    writer: ZipFileWriter<W>, manifest: ArchiveManifest,
    paths: PathIndex, blobs: PathIndex, memory: MetadataBudget, files: usize, uncompressed: u64,
}
impl<W: AsyncWrite + Unpin> AsyncArchiveStream<W> {
    pub fn new(writer: W, app_version: String, exported_at: String) -> Result<Self> {
        Self::with_manifest(writer, ArchiveManifest { format_version: FORMAT_VERSION,
            app_version: Some(app_version), exported_at: Some(exported_at), novels: Vec::new() }, default_limit())
    }

    fn with_manifest(writer: W, mut manifest: ArchiveManifest, limit: usize) -> Result<Self> {
        super::structure::version(manifest.format_version)?;
        if manifest.novels.len() > MAX_NOVELS { return Err(TransferError::TooLarge("too many novels".into())); }
        let files = manifest.novels.iter().try_fold(1usize, |count, novel| count.checked_add(novel.files.len()))
            .ok_or_else(allocation_limit)?;
        if files > MAX_ENTRIES { return Err(TransferError::TooLarge("too many files".into())); }
        let mut memory = MetadataBudget { used: 0, limit };
        memory.adopt_manifest(&manifest)?;
        // Legacy classification normalization replaces an existing tag string;
        // it cannot grow the retained model beyond the admitted original.
        for novel in &mut manifest.novels { super::attribute::normalize(novel)?; }
        memory.used = 0;
        memory.adopt_manifest(&manifest)?;
        super::structure::validate_with_budget(&manifest, &mut memory)?;
        manifest.format_version = FORMAT_VERSION;
        Ok(Self { writer: ZipFileWriter::new(writer),
            manifest, paths: PathIndex::default(), blobs: PathIndex::default(), memory, files: 1, uncompressed: 0 })
    }

    pub fn begin_novel(&mut self, mut novel: ArchiveNovel) -> Result<()> {
        if let Some(index) = self.manifest.novels.len().checked_sub(1) { self.end_novel(index)?; }
        if self.manifest.novels.len() >= MAX_NOVELS { return Err(TransferError::TooLarge("too many novels".into())); }
        // Incoming file bodies/records aren't part of incremental metadata.
        novel.files = Vec::new();
        let mut owned = MetadataBudget { used: 0, limit: self.memory.limit };
        owned.adopt_novel(&novel)?;
        self.memory.check(owned.used)?;
        super::attribute::normalize(&mut novel)?;
        self.memory.adopt_novel(&novel)?;
        self.memory.reserve(&mut self.manifest.novels, 1)?;
        self.manifest.novels.push(novel);
        self.paths.clear();
        Ok(())
    }

    fn normalized_path(&mut self, path: &str) -> Result<String> {
        // The format validator rejects paths over 4096 bytes before copying.
        self.memory.check(MetadataBudget::allocation::<u8>(path.len().min(4096))?)?;
        let path = validate_relative_path(path)?;
        self.memory.charge(MetadataBudget::allocation::<u8>(path.capacity())?)?;
        Ok(path)
    }
    fn folded_path(&self, path: &str) -> Result<[u8; 32]> {
        // Unicode lowercase may expand and relocate its buffer. These short
        // path temporaries are admitted too, without changing case semantics.
        let peak = MetadataBudget::allocation::<u8>(path.len().saturating_mul(6))?
            .checked_add(MetadataBudget::allocation::<u8>(path.len().saturating_mul(3))?).ok_or_else(allocation_limit)?;
        self.memory.check(peak)?;
        Ok(Sha256::digest(path.to_lowercase().as_bytes()).into())
    }
    fn reserve_directory_entry(&mut self) -> Result<()> {
        let length = self.writer.entry_metadata_len();
        let previous = self.writer.entry_metadata_capacity();
        let size = self.writer.entry_metadata_record_size();
        let capacity = self.memory.growth(length, previous, 1, size)?;
        if capacity != previous {
            self.writer.try_reserve_entry_metadata(capacity - length).map_err(|_| allocation_limit())?;
            self.memory.replace_allocation(previous, self.writer.entry_metadata_capacity(), size)?;
        }
        Ok(())
    }

    pub async fn add_reader<R: AsyncRead + Unpin>(&mut self, path: &str, reader: &mut R) -> Result<()> {
        let index = self.manifest.novels.len().checked_sub(1)
            .ok_or_else(|| TransferError::InvalidArchive("missing novel".into()))?;
        let path = self.normalized_path(path)?;
        self.memory.reserve(&mut self.manifest.novels[index].files, 1)?;
        let (size, sha256) = self.entry(index, &path, reader, None).await?;
        self.manifest.novels[index].files.push(ArchiveFile { path, bytes: Vec::new(), sha256: Some(sha256), size: Some(size), blob: None });
        Ok(())
    }

    async fn entry<R: AsyncRead + Unpin>(&mut self, index: usize, path: &str, reader: &mut R, expected_size: Option<u64>) -> Result<(u64, String)> {
        self.entry_to(index, path, reader, expected_size, EntryDest::Novel).await
    }

    async fn entry_to<R: AsyncRead + Unpin>(&mut self, index: usize, path: &str, reader: &mut R, expected_size: Option<u64>, dest: EntryDest) -> Result<(u64, String)> {
        let digest = self.folded_path(path)?;
        if !self.paths.insert(digest, &mut self.memory)? {
            return Err(TransferError::InvalidArchive(format!("duplicate file path {path:?}")));
        }
        self.files += 1;
        if self.files > MAX_ENTRIES { return Err(TransferError::TooLarge("too many files".into())); }
        let duplicate_first_size = if let EntryDest::BlobDuplicate(first) = &dest { Some(*first) } else { None };
        let filename = match dest {
            EntryDest::Novel => {
                let mut number = [0; 20];
                let digits = super::manifest_write::decimal(index as u64, &mut number);
                let mut filename = self.memory.string(b"novels/".len() + digits.len() + 1 + path.len())?;
                filename.push_str("novels/");
                filename.push_str(std::str::from_utf8(digits).expect("decimal index"));
                filename.push('/'); filename.push_str(path);
                Some(filename)
            }
            EntryDest::Blob(filename) => Some(filename),
            EntryDest::BlobDuplicate(_) => None,
        };
        let mut sha256 = self.memory.string(64)?;
        let mut entry = match filename {
            Some(filename) => {
                self.reserve_directory_entry()?;
                Some(self.writer.write_entry_stream(ZipEntryBuilder::new(filename.into(), Compression::Deflate)).await?)
            }
            None => None,
        };
        let mut bytes = vec![0; 64 * 1024];
        let mut hash = Sha256::new();
        let mut size = 0u64;
        loop {
            let count = reader.read(&mut bytes).await?;
            if count == 0 { break; }
            size = size.checked_add(count as u64).ok_or_else(|| TransferError::TooLarge("file size overflow".into()))?;
            if expected_size.is_some_and(|expected| size > expected) {
                return Err(TransferError::InvalidArchive(format!("size mismatch for {path:?}")));
            }
            if entry.is_some() {
                self.uncompressed = self.uncompressed.checked_add(count as u64)
                    .ok_or_else(|| TransferError::TooLarge("uncompressed total overflow".into()))?;
            }
            hash.update(&bytes[..count]);
            if let Some(entry) = entry.as_mut() { entry.write_all(&bytes[..count]).await?; }
        }
        if let Some(entry) = entry { entry.close().await?; }
        if duplicate_first_size.is_some_and(|first| size != first) {
            return Err(TransferError::InvalidArchive(format!("size mismatch for {path:?}")))
        }
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for byte in hash.finalize() { sha256.push(HEX[(byte >> 4) as usize] as char); sha256.push(HEX[(byte & 15) as usize] as char); }
        Ok((size, sha256))
    }

    fn end_novel(&self, index: usize) -> Result<()> {
        let novel = &self.manifest.novels[index];
        for file in &novel.files {
            for (slash, _) in file.path.match_indices('/') {
                let prefix = &file.path[..slash];
                if self.paths.contains(&self.folded_path(prefix)?) {
                    return Err(TransferError::InvalidArchive(format!("novel {index} file {prefix:?} is also used as a directory")));
                }
            }
        }
        if novel.virtual_members.is_none() && !novel.files.iter().any(|file| file.path == "toc.yaml") {
            return Err(TransferError::InvalidArchive(format!("novel {index} に toc.yaml がありません")));
        }
        if novel.virtual_members.is_some() && novel.files.iter().any(|file| !super::is_virtual_input_file(&file.path)) {
            return Err(TransferError::InvalidArchive("virtual parent contains non-input files".into()));
        }
        Ok(())
    }

    /// Adopt a decoded metadata model once instead of retaining a source model
    /// beside a second generated manifest. File readers must be immutable and
    /// supply exactly the declared size. No whole-file bytes are accepted here.
    pub async fn write_manifest<R: AsyncRead + Unpin, F>(writer: W, manifest: ArchiveManifest, open: F) -> Result<()>
    where F: FnMut(usize, &str, u64) -> Result<R> {
        Self::write_manifest_with_limit(writer, manifest, open, default_limit()).await
    }
    async fn write_manifest_with_limit<R: AsyncRead + Unpin, F>(writer: W, manifest: ArchiveManifest, mut open: F, limit: usize) -> Result<()>
    where F: FnMut(usize, &str, u64) -> Result<R> {
        for novel in &manifest.novels {
            for file in &novel.files {
                if file.size.is_none() { return Err(TransferError::InvalidArchive("missing expected file size".into())); }
                let digest = file.sha256.as_deref().ok_or_else(|| TransferError::InvalidArchive("missing expected file sha256".into()))?;
                super::protocol::check_sha256_hex(digest)?;
            }
        }
        let mut writer = Self::with_manifest(writer, manifest, limit)?;
        for index in 0..writer.manifest.novels.len() {
            writer.paths.clear();
            for position in 0..writer.manifest.novels[index].files.len() {
                let file = &mut writer.manifest.novels[index].files[position];
                if !file.bytes.is_empty() { return Err(TransferError::InvalidArchive("manifest must contain metadata, not file bodies".into())); }
                let size = file.size.ok_or_else(|| TransferError::InvalidArchive("missing file size".into()))?;
                let original = std::mem::take(&mut file.path);
                let illustration = super::projection::is_illustration_path(&original);
                let path = writer.normalized_path(&original)?;
                writer.memory.release_charge(MetadataBudget::allocation::<u8>(original.capacity())?);
                drop(original);
                // Illustrations route to the shared blob named by their expected
                // digest; a duplicate digest is read and hashed below but writes
                // no ZIP entry, keeping the caller's file_id/open sequence intact.
                let dest = if illustration {
                    let digest = digest_bytes(writer.manifest.novels[index].files[position]
                        .sha256.as_ref().expect("expected digest admitted"));
                    match writer.blobs.get(&digest) {
                        Some(first) => EntryDest::BlobDuplicate(first),
                        None => {
                            writer.blobs.insert_sized(digest, size, &mut writer.memory)?;
                            let expected = writer.manifest.novels[index].files[position]
                                .sha256.as_ref().expect("expected digest admitted");
                            let mut filename = writer.memory.string("blobs/".len() + 64)?;
                            filename.push_str("blobs/");
                            for byte in expected.bytes() { filename.push(byte.to_ascii_lowercase() as char); }
                            EntryDest::Blob(filename)
                        }
                    }
                } else { EntryDest::Novel };
                // A reader factory may retain its own bounded path string.
                let reader_path = MetadataBudget::allocation::<u8>(path.len())?;
                writer.memory.charge(reader_path)?;
                let mut reader = open(index, &path, size)?;
                let (actual, sha256) = writer.entry_to(index, &path, &mut reader, Some(size), dest).await?;
                drop(reader);
                writer.memory.release_charge(reader_path);
                if actual != size { return Err(TransferError::InvalidArchive(format!("size mismatch for {path:?}"))); }
                let file = &mut writer.manifest.novels[index].files[position];
                let old = file.sha256.as_ref().expect("expected digest admitted");
                if !old.eq_ignore_ascii_case(&sha256) {
                    return Err(TransferError::HashMismatch { path, expected: old.clone(), actual: sha256 });
                }
                writer.memory.release_charge(MetadataBudget::allocation::<u8>(old.capacity())?);
                let blob = if illustration {
                    let mut value = writer.memory.string(64)?;
                    value.push_str(&sha256);
                    Some(value)
                } else { None };
                if let Some(old_blob) = file.blob.as_ref() {
                    let capacity = old_blob.capacity();
                    writer.memory.release_charge(MetadataBudget::allocation::<u8>(capacity)?);
                }
                file.path = path; file.sha256 = Some(sha256); file.size = Some(actual); file.blob = blob;
            }
            writer.end_novel(index)?;
        }
        writer.finish().await
    }

    pub async fn finish(mut self) -> Result<()> {
        if let Some(index) = self.manifest.novels.len().checked_sub(1) { self.end_novel(index)?; }
        super::structure::validate_with_budget(&self.manifest, &mut self.memory)?;
        let mut count = super::stream::CountingWriter(0);
        serde_json::to_writer(&mut count, &self.manifest)?;
        if count.0 > MAX_MANIFEST_BYTES {
            return Err(TransferError::TooLarge("manifest exceeds metadata limit".into()));
        }
        self.uncompressed.checked_add(count.0).ok_or_else(|| TransferError::TooLarge("uncompressed total overflow".into()))?;
        let mut filename = self.memory.string(MANIFEST_PATH.len())?;
        filename.push_str(MANIFEST_PATH);
        self.reserve_directory_entry()?;
        let mut entry = self.writer.write_entry_stream(ZipEntryBuilder::new(filename.into(), Compression::Deflate)).await?;
        {
            let mut buffered = futures::io::BufWriter::with_capacity(64 * 1024, &mut entry);
            super::manifest_write::write(&mut buffered, &self.manifest).await?;
            buffered.flush().await?;
        }
        entry.close().await?;
        let mut sink = self.writer.close().await?;
        sink.flush().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn metadata() -> ArchiveManifest {
        ArchiveManifest { novels: vec![ArchiveNovel { title: "budget".into(),
            files: vec![ArchiveFile { path: "toc.yaml".into(), size: Some(3), sha256: Some(hex::encode(Sha256::digest(b"toc"))), ..Default::default() }],
            ..Default::default() }], ..Default::default() }
    }
    #[test]
    fn streaming_roundtrips_beyond_the_whole_value_file_budget() {
        futures::executor::block_on(async {
            struct Zeros(u64);
            impl AsyncRead for Zeros {
                fn poll_read(mut self: Pin<&mut Self>, _: &mut Context<'_>, bytes: &mut [u8]) -> Poll<std::io::Result<usize>> {
                    assert!(bytes.len() <= 64 * 1024);
                    let count = self.0.min(bytes.len() as u64) as usize;
                    bytes[..count].fill(0); self.0 -= count as u64; Poll::Ready(Ok(count))
                }
            }
            let size = super::super::UTILITY_FILE_BUDGET_BYTES + 1;
            let mut output = futures::io::Cursor::new(Vec::new());
            let mut writer = AsyncArchiveStream::new(&mut output, "test".into(), "fixed".into()).unwrap();
            writer.begin_novel(ArchiveNovel::default()).unwrap();
            writer.add_reader("toc.yaml", &mut Zeros(size)).await.unwrap();
            writer.finish().await.unwrap();
            let bytes: std::sync::Arc<[u8]> = output.into_inner().into();
            let archive_size = bytes.len() as u64;
            let mut archive = super::super::ValidatedArchive::open(
                move || Ok(futures::io::Cursor::new(bytes.clone())), archive_size, Default::default()).await.unwrap();
            archive.validate(|_, _| Ok(())).await.unwrap();
            assert_eq!(archive.total_uncompressed(), size);
            assert_eq!(archive.manifest().novels[0].files[0].size, Some(size));
        });
    }

    #[test]
    fn zip64_expected_sizes_above_u32_are_not_rejected_as_binary_caps() {
        futures::executor::block_on(async {
            let mut manifest = metadata(); manifest.novels[0].files[0].size = Some(u32::MAX as u64 + 1);
            let mut opened = false;
            let result = AsyncArchiveStream::write_manifest(futures::io::sink(), manifest, |_, _, size| {
                opened = true; assert!(size > u32::MAX as u64); Ok(futures::io::Cursor::new(b""))
            }).await;
            assert!(opened);
            assert!(matches!(result, Err(TransferError::InvalidArchive(message)) if message.contains("size mismatch")));
        });
    }

    #[test]
    fn export_rejects_missing_or_changed_expected_hash_instead_of_rewriting_it() {
        futures::executor::block_on(async {
            let mut missing = metadata(); missing.novels[0].files[0].sha256 = None;
            let mut output = futures::io::Cursor::new(Vec::new());
            let result = AsyncArchiveStream::write_manifest(&mut output, missing, |_, _, _| Ok(futures::io::Cursor::new(b"toc"))).await;
            assert!(result.is_err()); assert!(output.get_ref().is_empty());
            let mut changed = metadata(); changed.novels[0].files[0].sha256 = Some("0".repeat(64));
            let result = AsyncArchiveStream::write_manifest(&mut output, changed, |_, _, _| Ok(futures::io::Cursor::new(b"toc"))).await;
            assert!(matches!(result, Err(TransferError::HashMismatch { .. })));
            assert!(!output.get_ref().windows(4).any(|bytes| bytes == b"PK\x05\x06"));
        });
    }

    #[test]
    fn adopted_manifest_and_directory_growth_share_one_budget() {
        futures::executor::block_on(async {
            let manifest = metadata();
            let mut measured = MetadataBudget { used: 0, limit: usize::MAX };
            measured.adopt_manifest(&manifest).unwrap();
            let mut opened = false;
            let mut output = futures::io::Cursor::new(Vec::new());
            let result = AsyncArchiveStream::write_manifest_with_limit(&mut output, manifest, |_, _, _| {
                opened = true; Ok(futures::io::Cursor::new(b"toc"))
            }, measured.used - 1).await;
            assert!(matches!(result, Err(TransferError::TooLarge(_))));
            assert!(!opened);
            assert!(output.into_inner().is_empty());
        });
    }
    #[test]
    fn directory_record_growth_is_admitted_before_allocation_or_output() {
        let mut output = futures::io::Cursor::new(Vec::new());
        let mut writer = AsyncArchiveStream::with_manifest(&mut output, ArchiveManifest::default(), usize::MAX).unwrap();
        let bytes = MetadataBudget::allocation_bytes(1, writer.writer.entry_metadata_record_size()).unwrap();
        writer.memory.limit = bytes - 1;
        assert!(matches!(writer.reserve_directory_entry(), Err(TransferError::TooLarge(_))));
        assert_eq!(writer.writer.entry_metadata_capacity(), 0);
        drop(writer);
        assert!(output.into_inner().is_empty());
    }
    #[test]
    fn path_index_checks_reallocation_peak_and_preserves_duplicates() {
        let mut memory = MetadataBudget { used: 0, limit: 4096 };
        let mut paths = PathIndex::default();
        for byte in 0..7 { assert!(paths.insert([byte; 32], &mut memory).unwrap()); }
        assert!(!paths.insert([0; 32], &mut memory).unwrap());
        memory.limit = memory.used;
        let before = paths.slots.capacity();
        assert!(matches!(paths.insert([7; 32], &mut memory), Err(TransferError::TooLarge(_))));
        assert_eq!(paths.slots.capacity(), before);
        for byte in 0..7 { assert!(paths.contains(&[byte; 32])); }
        paths.clear();
        assert!(paths.insert([0; 32], &mut memory).unwrap());
        assert!(!paths.insert([0; 32], &mut memory).unwrap());
    }
    #[test]
    fn retained_filename_copies_eventually_exhaust_metadata_not_payload_limits() {
        futures::executor::block_on(async {
            struct ReadProbe<'a>(&'a mut usize);
            impl AsyncRead for ReadProbe<'_> {
                fn poll_read(self: Pin<&mut Self>, _: &mut Context<'_>, _: &mut [u8]) -> Poll<std::io::Result<usize>> {
                    *self.get_mut().0 += 1;
                    Poll::Ready(Ok(0))
                }
            }
            let mut output = futures::io::Cursor::new(Vec::new());
            let mut writer = AsyncArchiveStream::with_manifest(&mut output, ArchiveManifest::default(), 16 * 1024).unwrap();
            writer.begin_novel(ArchiveNovel::default()).unwrap();
            writer.add_reader("toc.yaml", &mut futures::io::Cursor::new(b"toc")).await.unwrap();
            let mut admitted = 0;
            loop {
                let path = format!("{admitted:04}-{}.bin", "a".repeat(120));
                let mut reads = 0;
                match writer.add_reader(&path, &mut ReadProbe(&mut reads)).await {
                    Ok(()) => { admitted += 1; assert_eq!(reads, 1); }
                    Err(TransferError::TooLarge(_)) => { assert_eq!(reads, 0); break; }
                    Err(error) => panic!("unexpected rejection: {error}"),
                }
                assert!(admitted < 100, "retained metadata was not charged");
            }
            assert!(admitted >= 4, "test must exercise cumulative metadata, not a single long path");
        });
    }
    #[test]
    fn adopted_manifest_roundtrips_without_a_second_file_record_model() {
        futures::executor::block_on(async {
            let mut output = futures::io::Cursor::new(Vec::new());
            AsyncArchiveStream::write_manifest_with_limit(&mut output, metadata(), |_, path, size| {
                assert_eq!(path, "toc.yaml"); assert_eq!(size, 3);
                Ok(futures::io::Cursor::new(b"toc"))
            }, 16 * 1024).await.unwrap();
            let bytes = output.into_inner();
            let size = bytes.len() as u64;
            let parsed = super::super::validate_archive(futures::io::Cursor::new(bytes), size).await.unwrap();
            assert_eq!(parsed.novels[0].files[0].size, Some(3));
        });
    }

    fn shared_illustration_manifest(image: &[u8]) -> ArchiveManifest {
        let file = |path: &str, bytes: &[u8]| ArchiveFile { path: path.into(),
            size: Some(bytes.len() as u64), sha256: Some(hex::encode(Sha256::digest(bytes))),
            ..Default::default() };
        ArchiveManifest { format_version: 2, novels: (0..2).map(|index| ArchiveNovel {
            toc_url: format!("https://example.test/{index}/"), title: format!("作品 {index}"),
            files: vec![file("toc.yaml", format!("toc{index}").as_bytes()),
                file(&format!("挿絵/{index}.png"), image)],
            ..Default::default() }).collect(), ..Default::default() }
    }

    #[test]
    fn write_manifest_shares_illustration_blobs_across_novels() {
        futures::executor::block_on(async {
            let image: &[u8] = b"shared-image";
            let digest = hex::encode(Sha256::digest(image));
            let mut output = futures::io::Cursor::new(Vec::new());
            let mut opened: Vec<(usize, String)> = Vec::new();
            AsyncArchiveStream::write_manifest(&mut output, shared_illustration_manifest(image), |index, path, size| {
                opened.push((index, path.to_owned()));
                let body = if path == "toc.yaml" { format!("toc{index}").into_bytes() }
                    else { assert_eq!(size, image.len() as u64); image.to_vec() };
                Ok(futures::io::Cursor::new(body))
            }).await.unwrap();
            // Duplicates still open their reader so WASM file_id order stays aligned.
            assert_eq!(opened, vec![(0, "toc.yaml".into()), (0, "挿絵/0.png".into()),
                (1, "toc.yaml".into()), (1, "挿絵/1.png".into())]);
            let bytes = output.into_inner();
            let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes.clone())).unwrap();
            let names: Vec<String> = (0..archive.len())
                .map(|index| archive.by_index(index).unwrap().name().unwrap().into_owned()).collect();
            let blob_name = format!("blobs/{digest}");
            assert_eq!(names.iter().filter(|name| name.starts_with("blobs/")).count(), 1);
            assert!(names.contains(&blob_name));
            assert!(names.contains(&"novels/0/toc.yaml".to_string()));
            assert!(!names.iter().any(|name| name.contains("挿絵")));
            let mut blob = Vec::new();
            std::io::Read::read_to_end(&mut archive.by_name(&blob_name).unwrap(), &mut blob).unwrap();
            assert_eq!(blob, image);
            drop(archive);
            let restored = super::super::validate_archive(futures::io::Cursor::new(bytes.clone()), bytes.len() as u64).await.unwrap();
            assert_eq!(restored.format_version, 3);
            for novel in &restored.novels {
                let file = novel.files.iter().find(|file| file.path.starts_with("挿絵/")).unwrap();
                assert_eq!(file.blob.as_deref(), Some(digest.as_str()));
                assert_eq!(file.sha256.as_deref(), Some(digest.as_str()));
                assert_eq!(file.size, Some(image.len() as u64));
                assert_eq!(novel.files.iter().find(|file| file.path == "toc.yaml").unwrap().blob, None);
            }
        });
    }

    #[test]
    fn write_manifest_blob_duplicates_still_verify_hash_and_first_size() {
        futures::executor::block_on(async {
            let image: &[u8] = b"shared-image";
            // Same-size different bytes for the duplicate illustration.
            let mut output = futures::io::Cursor::new(Vec::new());
            let result = AsyncArchiveStream::write_manifest(&mut output, shared_illustration_manifest(image), |index, path, _| {
                let body = if path == "toc.yaml" { format!("toc{index}").into_bytes() }
                    else if index == 0 { image.to_vec() } else { vec![b'x'; image.len()] };
                Ok(futures::io::Cursor::new(body))
            }).await;
            assert!(matches!(result, Err(TransferError::HashMismatch { .. })));
            // Declared size disagreeing with the first stored blob of the same digest.
            let mut manifest = shared_illustration_manifest(image);
            let duplicate = &mut manifest.novels[1].files[1];
            duplicate.size = Some(image.len() as u64 + 8);
            let result = AsyncArchiveStream::write_manifest(futures::io::sink(), manifest, |index, path, _| {
                let body = if path == "toc.yaml" { format!("toc{index}").into_bytes() }
                    else if index == 0 { image.to_vec() } else { vec![b'x'; image.len() + 8] };
                Ok(futures::io::Cursor::new(body))
            }).await;
            assert!(matches!(result, Err(TransferError::InvalidArchive(message)) if message.contains("size mismatch")));
        });
    }

    #[test]
    fn blob_index_returns_first_size_and_charges_growth() {
        let mut memory = MetadataBudget { used: 0, limit: 4096 };
        let mut blobs = PathIndex::default();
        for byte in 0..7u8 {
            assert_eq!(blobs.insert_sized([byte; 32], byte as u64, &mut memory).unwrap(), None);
        }
        assert_eq!(blobs.insert_sized([1; 32], 99, &mut memory).unwrap(), Some(1));
        assert_eq!(blobs.get(&[1; 32]), Some(1));
        memory.limit = memory.used;
        let before = blobs.slots.capacity();
        assert!(matches!(blobs.insert_sized([7; 32], 1, &mut memory), Err(TransferError::TooLarge(_))));
        assert_eq!(blobs.slots.capacity(), before);
        assert_eq!(blobs.get(&[1; 32]), Some(1));
        assert_eq!(blobs.get(&[7; 32]), None);
    }
}
