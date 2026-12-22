//! Incremental ZIP output. Bodies are read and written in 64 KiB chunks; only
//! manifest metadata and the ZIP directory remain resident until completion.
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};

use sha2::{Digest, Sha256};
use zip::write::{SimpleFileOptions, StreamWriter};
use zip::{CompressionMethod, ZipWriter};

use super::{ArchiveFile, ArchiveManifest, ArchiveNovel, FORMAT_VERSION, MANIFEST_PATH,
    MAX_ENTRIES, MAX_MANIFEST_BYTES, MAX_NOVELS, Result, TransferError};
use super::archive::{reject_file_directory_conflicts, validate_relative_path};

pub struct ArchiveStream<W: Write> {
    writer: ZipWriter<StreamWriter<W>>,
    manifest: ArchiveManifest,
    paths: HashSet<[u8; 32]>,
    blobs: HashMap<String, u64>,
    files: usize,
    uncompressed: u64,
}

impl<W: Write> ArchiveStream<W> {
    pub fn new(writer: W, app_version: String, exported_at: String) -> Self {
        Self {
            writer: ZipWriter::new_stream(writer),
            manifest: ArchiveManifest { format_version: FORMAT_VERSION,
                app_version: Some(app_version), exported_at: Some(exported_at), novels: Vec::new() },
            paths: HashSet::new(), blobs: HashMap::new(), files: 1, uncompressed: 0,
        }
    }

    pub fn begin_novel(&mut self, mut novel: ArchiveNovel) -> Result<()> {
        self.end_novel()?;
        if self.manifest.novels.len() >= MAX_NOVELS {
            return Err(TransferError::TooLarge(format!("作品数の上限は {MAX_NOVELS} 件です")));
        }
        novel.files.clear();
        super::attribute::normalize(&mut novel)?;
        self.manifest.novels.push(novel);
        self.paths.clear();
        Ok(())
    }

    pub fn set_subtitle(&mut self, subtitle: Option<String>) {
        if let Some(novel) = self.manifest.novels.last_mut() {
            novel.subtitle = subtitle;
        }
    }

    pub fn add_file(&mut self, path: &str, bytes: &[u8]) -> Result<()> {
        self.add_reader(path, &mut std::io::Cursor::new(bytes))
    }

    /// Copy one entry without retaining its body. The destination's `Write`
    /// implementation provides backpressure and cancellation.
    pub fn add_reader(&mut self, path: &str, reader: &mut dyn Read) -> Result<()> {
        let path = validate_relative_path(path)?;
        let index = self.manifest.novels.len().checked_sub(1)
            .ok_or_else(|| TransferError::InvalidArchive("作品が指定されていません".into()))?;
        if !self.paths.insert(Sha256::digest(path.to_lowercase().as_bytes()).into()) {
            return Err(TransferError::InvalidArchive(format!("duplicate file path {path:?}")));
        }
        self.files += 1;
        if self.files > MAX_ENTRIES {
            return Err(TransferError::TooLarge("転送データの件数が上限を超えています".into()));
        }
        self.writer.start_file(format!("novels/{index}/{path}"), options())?;
        let mut buffer = [0u8; 64 * 1024];
        let mut hash = Sha256::new();
        let mut size = 0u64;
        loop {
            let count = reader.read(&mut buffer).map_err(zip_io)?;
            if count == 0 { break; }
            size = size.checked_add(count as u64).ok_or_else(|| TransferError::TooLarge("file size overflow".into()))?;
            self.uncompressed = self.uncompressed.checked_add(count as u64)
                .ok_or_else(|| TransferError::TooLarge("uncompressed total overflow".into()))?;
            hash.update(&buffer[..count]);
            self.writer.write_all(&buffer[..count]).map_err(zip_io)?;
        }
        self.manifest.novels[index].files.push(ArchiveFile {
            path, bytes: Vec::new(), sha256: Some(hex::encode(hash.finalize())), size: Some(size), blob: None,
        });
        Ok(())
    }

    /// Store an illustration once as the content-addressed entry
    /// `blobs/<lowercase sha256>`. The reader is always consumed fully and
    /// hashed: a duplicate digest writes no ZIP entry (its size must match
    /// the first stored blob) but still records the same `blob` reference.
    pub fn add_blob_reader(&mut self, path: &str, reader: &mut dyn Read, expected_sha256: &str) -> Result<()> {
        let path = validate_relative_path(path)?;
        let index = self.manifest.novels.len().checked_sub(1)
            .ok_or_else(|| TransferError::InvalidArchive("作品が指定されていません".into()))?;
        super::protocol::check_sha256_hex(expected_sha256)?;
        let expected_lower = expected_sha256.to_ascii_lowercase();
        if !self.paths.insert(Sha256::digest(path.to_lowercase().as_bytes()).into()) {
            return Err(TransferError::InvalidArchive(format!("duplicate file path {path:?}")));
        }
        self.files += 1;
        if self.files > MAX_ENTRIES {
            return Err(TransferError::TooLarge("転送データの件数が上限を超えています".into()));
        }
        let first_size = self.blobs.get(&expected_lower).copied();
        if first_size.is_none() {
            self.writer.start_file(format!("blobs/{expected_lower}"), options())?;
        }
        let mut buffer = [0u8; 64 * 1024];
        let mut hash = Sha256::new();
        let mut size = 0u64;
        loop {
            let count = reader.read(&mut buffer).map_err(zip_io)?;
            if count == 0 { break; }
            size = size.checked_add(count as u64).ok_or_else(|| TransferError::TooLarge("file size overflow".into()))?;
            if first_size.is_none() {
                self.uncompressed = self.uncompressed.checked_add(count as u64)
                    .ok_or_else(|| TransferError::TooLarge("uncompressed total overflow".into()))?;
            }
            hash.update(&buffer[..count]);
            if first_size.is_none() {
                self.writer.write_all(&buffer[..count]).map_err(zip_io)?;
            }
        }
        if first_size.is_some_and(|first| size != first) {
            return Err(TransferError::InvalidArchive(format!("size mismatch for {path:?}")));
        }
        let actual = hex::encode(hash.finalize());
        if !actual.eq_ignore_ascii_case(&expected_lower) {
            return Err(TransferError::HashMismatch { path, expected: expected_sha256.to_owned(), actual });
        }
        if first_size.is_none() { self.blobs.insert(expected_lower.clone(), size); }
        self.manifest.novels[index].files.push(ArchiveFile {
            path, bytes: Vec::new(), sha256: Some(actual), size: Some(size), blob: Some(expected_lower),
        });
        Ok(())
    }

    fn end_novel(&self) -> Result<()> {
        if let Some(novel) = self.manifest.novels.last() {
            let index = self.manifest.novels.len() - 1;
            reject_file_directory_conflicts(novel.files.iter().map(|file| file.path.as_str()), index)?;
            if novel.virtual_members.is_none() && !novel.files.iter().any(|file| file.path == "toc.yaml") {
                return Err(TransferError::InvalidArchive(format!("{} に toc.yaml がありません", novel.title)));
            }
            if novel.virtual_members.is_some() && novel.files.iter().any(|file| !super::is_virtual_input_file(&file.path)) {
                return Err(TransferError::InvalidArchive("virtual parent contains non-input files".into()));
            }
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        self.end_novel()?;
        super::structure::validate(&self.manifest)?;
        // Count without allocating a second manifest, then serialize directly
        // into the compressor. Even the directory is written to the sink.
        let mut counter = CountingWriter(0);
        serde_json::to_writer(&mut counter, &self.manifest)?;
        self.uncompressed.checked_add(counter.0).ok_or_else(|| TransferError::TooLarge("uncompressed total overflow".into()))?;
        if counter.0 > MAX_MANIFEST_BYTES {
            return Err(TransferError::TooLarge("manifest を含む転送データが上限を超えています".into()));
        }
        self.writer.start_file(MANIFEST_PATH, options())?;
        serde_json::to_writer(&mut self.writer, &self.manifest)?;
        self.writer.finish()?;
        Ok(())
    }
}

pub(super) struct CountingWriter(pub u64);

impl Write for CountingWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.checked_add(bytes.len() as u64)
            .ok_or_else(|| std::io::Error::other("manifest size overflow"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

fn options() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated).large_file(true)
        .last_modified_time(zip::DateTime::default())
}

fn zip_io(error: std::io::Error) -> TransferError {
    TransferError::Zip(zip::result::ZipError::Io(error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes); Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }

    #[test]
    fn streamed_archive_roundtrips_all_158_novels_and_their_hashes() {
        let sink = Sink::default();
        let mut stream = ArchiveStream::new(sink.clone(), "test".into(), "fixed".into());
        for index in 0..158 {
            stream.begin_novel(ArchiveNovel { toc_url: format!("https://example.test/{index}/"),
                title: format!("作品 {index}"), author: "作者".into(), sitename: "site".into(),
                novel_type: 1, ..Default::default() }).unwrap();
            stream.add_file("toc.yaml", format!("title: 作品 {index}\n").as_bytes()).unwrap();
            stream.add_file("本文/1 話.yaml", format!("body: 本文 {index}\n").as_bytes()).unwrap();
        }
        stream.finish().unwrap();
        let data = sink.0.lock().unwrap();
        let parsed = super::super::parse_archive(&data).unwrap();
        assert_eq!(parsed.novels.len(), 158);
        for (index, novel) in parsed.novels.iter().enumerate() {
            assert_eq!(novel.files.iter().find(|(path, _)| path == "本文/1 話.yaml").unwrap().1,
                format!("body: 本文 {index}\n").as_bytes());
        }
    }

    #[test]
    fn stream_rejects_missing_toc_and_unsafe_or_conflicting_paths() {
        let mut writer = ArchiveStream::new(Vec::new(), "test".into(), "fixed".into());
        writer.begin_novel(ArchiveNovel::default()).unwrap();
        assert!(writer.add_file("../escape", b"bad").is_err());
        writer.add_file("toc.yaml", b"toc").unwrap();
        writer.add_file("a", b"file").unwrap();
        writer.add_file("a/b", b"child").unwrap();
        assert!(writer.finish().is_err());
        let mut writer = ArchiveStream::new(Vec::new(), "test".into(), "fixed".into());
        writer.begin_novel(ArchiveNovel::default()).unwrap();
        writer.add_file("body.yaml", b"body").unwrap();
        assert!(writer.finish().is_err());
    }

    #[test]
    fn blob_reader_stores_each_digest_once_across_novels() {
        let sink = Sink::default();
        let mut stream = ArchiveStream::new(sink.clone(), "test".into(), "fixed".into());
        let image: &[u8] = b"illustration-bytes";
        let digest = hex::encode(Sha256::digest(image));
        for index in 0..2 {
            stream.begin_novel(ArchiveNovel { toc_url: format!("https://example.test/{index}/"),
                title: format!("作品 {index}"), author: "作者".into(), sitename: "site".into(),
                novel_type: 1, ..Default::default() }).unwrap();
            stream.add_file("toc.yaml", b"toc").unwrap();
            // Uppercase expected digest on the duplicate still resolves to the same blob.
            let expected = if index == 0 { digest.clone() } else { digest.to_uppercase() };
            stream.add_blob_reader(&format!("挿絵/{index}.png"), &mut std::io::Cursor::new(image), &expected).unwrap();
        }
        // An illustration added through add_reader stays an ordinary per-novel entry.
        stream.add_reader("挿絵/manual.png", &mut std::io::Cursor::new(image)).unwrap();
        stream.finish().unwrap();
        let data = sink.0.lock().unwrap().clone();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(data)).unwrap();
        let names: Vec<String> = (0..archive.len())
            .map(|index| archive.by_index(index).unwrap().name().unwrap().into_owned()).collect();
        let blob_name = format!("blobs/{digest}");
        assert_eq!(names.iter().filter(|name| name.starts_with("blobs/")).count(), 1);
        assert!(names.contains(&blob_name));
        assert!(names.contains(&"novels/1/挿絵/manual.png".to_string()));
        let mut blob = Vec::new();
        archive.by_name(&blob_name).unwrap().read_to_end(&mut blob).unwrap();
        assert_eq!(blob, image);
        let mut manifest_bytes = Vec::new();
        archive.by_name("manifest.json").unwrap().read_to_end(&mut manifest_bytes).unwrap();
        let manifest: ArchiveManifest = serde_json::from_slice(&manifest_bytes).unwrap();
        assert_eq!(manifest.format_version, 3);
        for novel in &manifest.novels {
            let file = novel.files.iter().find(|file| file.path.starts_with("挿絵/") && file.blob.is_some()).unwrap();
            assert_eq!(file.blob.as_deref(), Some(digest.as_str()));
            assert_eq!(file.sha256.as_deref(), Some(digest.as_str()));
            assert_eq!(file.size, Some(image.len() as u64));
        }
        let manual = manifest.novels[1].files.iter().find(|file| file.path == "挿絵/manual.png").unwrap();
        assert_eq!(manual.blob, None);
    }

    #[test]
    fn blob_reader_verifies_expected_hash_and_first_stored_size() {
        let image: &[u8] = b"abcd";
        let digest = hex::encode(Sha256::digest(image));
        // Wrong expected digest on the first occurrence is a hash mismatch.
        let mut stream = ArchiveStream::new(Vec::new(), "test".into(), "fixed".into());
        stream.begin_novel(ArchiveNovel::default()).unwrap();
        stream.add_file("toc.yaml", b"toc").unwrap();
        let result = stream.add_blob_reader("挿絵/a.png", &mut std::io::Cursor::new(image), &"0".repeat(64));
        assert!(matches!(result, Err(TransferError::HashMismatch { .. })));
        // Duplicates are read and verified without a second ZIP entry.
        let mut stream = ArchiveStream::new(Vec::new(), "test".into(), "fixed".into());
        for (index, bytes) in [(0usize, image), (1, &b"wxyz"[..]), (2, &b"ab"[..])] {
            stream.begin_novel(ArchiveNovel { toc_url: format!("https://example.test/{index}/"),
                ..Default::default() }).unwrap();
            stream.add_file("toc.yaml", b"toc").unwrap();
            let result = stream.add_blob_reader(&format!("挿絵/{index}.png"), &mut std::io::Cursor::new(bytes), &digest);
            match index {
                0 => result.unwrap(),
                1 => assert!(matches!(result, Err(TransferError::HashMismatch { .. }))),
                _ => assert!(matches!(result, Err(TransferError::InvalidArchive(message)) if message.contains("size mismatch"))),
            }
        }
        // A malformed expected digest is rejected before anything is stored.
        let mut stream = ArchiveStream::new(Vec::new(), "test".into(), "fixed".into());
        stream.begin_novel(ArchiveNovel::default()).unwrap();
        assert!(stream.add_blob_reader("挿絵/a.png", &mut std::io::Cursor::new(image), "not-hex").is_err());
    }
}
