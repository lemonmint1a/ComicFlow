//! Explicit file list source (multiple files opened at once).

use std::path::{Path, PathBuf};

use super::{PageBytes, PageEntry, Source, SourceError, read_file_view};
use crate::formats;

pub struct ListSource {
    uid: String,
    display: String,
    pages: Vec<PageEntry>,
}

impl ListSource {
    pub fn new(paths: &[PathBuf]) -> Result<Self, SourceError> {
        let mut pages = Vec::new();

        for path in paths {
            if !path.is_file() || !formats::is_image_name(path) {
                continue;
            }
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            pages.push(PageEntry {
                path: path.clone(),
                name,
                size: 0,
                modified: None,
            });
        }

        if pages.is_empty() {
            return Err(SourceError::new("선택한 파일에 이미지가 없습니다"));
        }
        // Explorer does not guarantee that a multi-selection arrives in
        // natural sort order. Use the same ordering as a folder so `page2`
        // stays before `page10`.
        pages.sort_by(|a, b| formats::natural_cmp(&a.name, &b.name));

        let uid = format!("list:{}:{}", pages.len(), pages[0].path.display());
        let display = format!("선택한 파일 {}개", pages.len());

        Ok(Self {
            uid,
            display,
            pages,
        })
    }
}

impl Source for ListSource {
    fn uid(&self) -> &str {
        &self.uid
    }

    fn display_name(&self) -> &str {
        &self.display
    }

    fn path(&self) -> Option<&Path> {
        // A multi-image selection has no single recent/bookmark key. Returning
        // the first path made a later recent click reopen that image's whole
        // folder instead of the original selection.
        (self.pages.len() == 1).then(|| self.pages[0].path.as_path())
    }

    fn kind(&self) -> &'static str {
        "list"
    }

    fn len(&self) -> usize {
        self.pages.len()
    }

    fn page_name(&self, index: usize) -> Option<&str> {
        self.pages.get(index).map(|page| page.name.as_str())
    }

    fn page_path(&self, index: usize) -> Option<&Path> {
        self.pages.get(index).map(|page| page.path.as_path())
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
        let page = self
            .pages
            .get(index)
            .ok_or_else(|| SourceError::new("페이지 범위를 벗어났습니다"))?;
        read_file_view(&page.path).map(|view| view.as_slice().to_vec())
    }

    fn read_page_view(&self, index: usize) -> Result<PageBytes, SourceError> {
        let page = self
            .pages
            .get(index)
            .ok_or_else(|| SourceError::new("페이지 범위를 벗어났습니다"))?;
        read_file_view(&page.path)
    }
}
