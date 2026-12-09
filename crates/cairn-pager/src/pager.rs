//! Direct page file I/O. The buffer pool sits above this type.

use crate::error::{Error, Result};
use crate::page::{Page, PAGE_SIZE};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const META_MAGIC: &[u8; 8] = b"CAIRN01\0";
pub const FORMAT_VERSION: u32 = 1;
pub const META_PAGE: u64 = 0;
pub const CATALOG_PAGE: u64 = 1;

pub struct Pager {
    file: File,
    path: PathBuf,
    page_count: u64,
}

impl Pager {
    /// Open or create a page file. A fresh file gets a meta page and a catalog
    /// page; both are synced before the pager is returned.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(&path)?;
        let len = file.metadata()?.len();
        if len % PAGE_SIZE as u64 != 0 {
            return Err(Error::corrupt(format!(
                "page file length {len} is not a multiple of {PAGE_SIZE}"
            )));
        }
        let mut pager = Pager {
            file,
            path,
            page_count: len / PAGE_SIZE as u64,
        };
        if pager.page_count == 0 {
            let meta = new_meta_page();
            pager.write_page(&meta)?;
            let catalog = Page::new(CATALOG_PAGE, crate::page::PAGE_CATALOG);
            pager.write_page(&catalog)?;
            pager.sync()?;
        } else {
            pager.validate_meta()?;
        }
        Ok(pager)
    }

    fn validate_meta(&mut self) -> Result<()> {
        if self.page_count < 2 {
            return Err(Error::corrupt("page file is missing meta/catalog pages"));
        }
        let meta = self.read_page(META_PAGE)?;
        if meta.page_type() != crate::page::PAGE_META {
            return Err(Error::corrupt("page 0 is not a meta page"));
        }
        let bytes = meta.as_bytes();
        if &bytes[crate::page::HEADER_SIZE..crate::page::HEADER_SIZE + 8] != META_MAGIC {
            return Err(Error::corrupt("bad database magic"));
        }
        let mut v = [0u8; 4];
        v.copy_from_slice(&bytes[crate::page::HEADER_SIZE + 8..crate::page::HEADER_SIZE + 12]);
        let version = u32::from_le_bytes(v);
        if version != FORMAT_VERSION {
            return Err(Error::corrupt(format!(
                "unsupported format version {version} (expected {FORMAT_VERSION})"
            )));
        }
        let cat = self.read_page(CATALOG_PAGE)?;
        if cat.page_type() != crate::page::PAGE_CATALOG {
            return Err(Error::corrupt("page 1 is not a catalog page"));
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn page_count(&self) -> u64 {
        self.page_count
    }

    pub fn read_page(&mut self, id: u64) -> Result<Page> {
        if id >= self.page_count {
            return Err(Error::not_found(format!(
                "page {id} is beyond EOF ({})",
                self.page_count
            )));
        }
        let mut buf = vec![0u8; PAGE_SIZE];
        self.file.seek(SeekFrom::Start(id * PAGE_SIZE as u64))?;
        self.file.read_exact(&mut buf)?;
        let page = Page::from_bytes(&buf)?;
        if page.id() != id {
            return Err(Error::corrupt(format!(
                "page at offset {id} has id {}",
                page.id()
            )));
        }
        Ok(page)
    }

    pub fn write_page(&mut self, page: &Page) -> Result<()> {
        let id = page.id();
        if id > 1_000_000_000 {
            return Err(Error::invalid("page id out of range"));
        }
        let bytes = page.copy_sealed();
        self.file.seek(SeekFrom::Start(id * PAGE_SIZE as u64))?;
        self.file.write_all(&bytes)?;
        if id >= self.page_count {
            self.page_count = id + 1;
        }
        Ok(())
    }

    /// Reserve the next page id. The caller is responsible for writing it.
    pub fn allocate_page(&mut self) -> Result<u64> {
        let id = self.page_count;
        if id >= 1_000_000_000 {
            return Err(Error::limit("database reached maximum page count"));
        }
        self.page_count += 1;
        Ok(id)
    }

    pub fn sync(&mut self) -> Result<()> {
        self.file.sync_all()?;
        Ok(())
    }

    pub fn file_len(&self) -> Result<u64> {
        Ok(self.file.metadata()?.len())
    }
}

fn new_meta_page() -> Page {
    let p = Page::new(META_PAGE, crate::page::PAGE_META);
    // The record area is not used; write the format header directly after the
    // page header.
    let mut bytes = p.into_bytes();
    let at = crate::page::HEADER_SIZE;
    bytes[at..at + 8].copy_from_slice(META_MAGIC);
    bytes[at + 8..at + 12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    bytes[at + 12..at + 16].copy_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
    // Re-seal after direct writes.
    bytes[16..20].fill(0);
    let crc = crate::checksum::crc32c(&bytes);
    bytes[16..20].copy_from_slice(&crc.to_le_bytes());
    Page::from_bytes(&bytes).expect("fresh meta page must be valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "cairn-pager-test-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn create_and_reopen() {
        let dir = tmpdir("reopen");
        let path = dir.join("db");
        {
            let mut p = Pager::open(&path).unwrap();
            assert_eq!(p.page_count(), 2);
            let id = p.allocate_page().unwrap();
            assert_eq!(id, 2);
            let mut page = Page::new(id, crate::page::PAGE_HEAP);
            page.insert_record(b"hello").unwrap();
            p.write_page(&page).unwrap();
            p.sync().unwrap();
        }
        let mut p = Pager::open(&path).unwrap();
        assert_eq!(p.page_count(), 3);
        let page = p.read_page(2).unwrap();
        assert_eq!(page.get_record(0).unwrap(), b"hello");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn truncated_file_is_rejected() {
        let dir = tmpdir("truncated");
        let path = dir.join("db");
        {
            let _ = Pager::open(&path).unwrap();
        }
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"junk").unwrap();
        drop(f);
        let err = match Pager::open(&path) {
            Ok(_) => panic!("expected error"),
            Err(e) => e,
        };
        assert!(matches!(err, Error::Corrupt(_)));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn bad_magic_is_rejected() {
        let dir = tmpdir("magic");
        let path = dir.join("db");
        {
            let _ = Pager::open(&path).unwrap();
        }
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[crate::page::HEADER_SIZE] = b'X';
        std::fs::write(&path, &bytes).unwrap();
        let err = match Pager::open(&path) {
            Ok(_) => panic!("expected error"),
            Err(e) => e,
        };
        assert!(matches!(err, Error::Corrupt(_)));
        std::fs::remove_dir_all(dir).ok();
    }
}
