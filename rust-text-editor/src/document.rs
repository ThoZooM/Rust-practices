use std::{
    collections::VecDeque,
    fs,
    io::{self, Write},
    ops::Range,
    path::{Path, PathBuf},
};

const HISTORY_LIMIT: usize = 64;
const UTF8_BOM: &str = "\u{feff}";

#[derive(Default)]
pub struct Document {
    pub text: String,
    path: Option<PathBuf>,
    saved: String,
    bom: bool,
    previous: String,
    undo: VecDeque<String>,
    redo: Vec<String>,
}

impl Document {
    pub fn open(path: PathBuf) -> io::Result<Self> {
        let contents = fs::read_to_string(&path)?;
        let bom = contents.starts_with(UTF8_BOM);
        let text = contents.strip_prefix(UTF8_BOM).unwrap_or(&contents);
        Ok(Self {
            text: text.to_owned(),
            previous: text.to_owned(),
            saved: text.to_owned(),
            path: Some(path),
            bom,
            ..Default::default()
        })
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn name(&self) -> &str {
        self.path()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .unwrap_or("Без имени")
    }

    pub fn is_dirty(&self) -> bool {
        self.text != self.saved
    }

    pub fn save(&mut self, path: PathBuf) -> io::Result<()> {
        // Resolve existing links and aliases before comparing the saved contents.
        let path = match fs::canonicalize(&path) {
            Ok(path) => path,
            Err(error) if error.kind() == io::ErrorKind::NotFound => path,
            Err(error) => return Err(error),
        };
        let current_path = self
            .path()
            .map(|old| fs::canonicalize(old).unwrap_or_else(|_| old.to_path_buf()));
        if current_path.as_deref() == Some(path.as_path()) {
            let disk = fs::read_to_string(&path)?;
            let expected = if self.bom {
                disk.strip_prefix(UTF8_BOM)
            } else {
                Some(disk.as_str())
            };
            if expected != Some(self.saved.as_str()) {
                return Err(io::Error::other(
                    "Файл изменился на диске. Используйте «Сохранить как» и выберите другое имя.",
                ));
            }
        }

        // Replace the target only after its complete new contents are written.
        let directory = path
            .parent()
            .ok_or_else(|| io::Error::other("Некорректный путь"))?;
        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
        if self.bom {
            temporary.write_all(UTF8_BOM.as_bytes())?;
        }
        temporary.write_all(self.text.as_bytes())?;
        temporary.as_file().sync_all()?;
        temporary.persist(&path).map_err(|error| error.error)?;

        self.saved.clone_from(&self.text);
        self.path = Some(path);
        Ok(())
    }

    pub fn record_edit(&mut self) {
        if self.text == self.previous {
            return;
        }
        self.redo.clear();
        if self.undo.len() == HISTORY_LIMIT {
            self.undo.pop_front();
        }
        self.undo
            .push_back(std::mem::replace(&mut self.previous, self.text.clone()));
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        if let Some(text) = self.undo.pop_back() {
            self.redo.push(std::mem::replace(&mut self.text, text));
            self.previous.clone_from(&self.text);
        }
    }

    pub fn redo(&mut self) {
        if let Some(text) = self.redo.pop() {
            self.undo.push_back(std::mem::replace(&mut self.text, text));
            self.previous.clone_from(&self.text);
        }
    }

    pub fn find(&self, query: &str, from: usize) -> Option<Range<usize>> {
        if query.is_empty() {
            return None;
        }
        let start = self
            .text
            .get(from..)
            .and_then(|tail| tail.find(query))
            .map(|offset| from + offset)
            .or_else(|| self.text.find(query))?;
        Some(start..start + query.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_utf8_with_bom_and_reopens() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("заметка.txt");
        fs::write(&path, "\u{feff}Первая строка\r\n")?;

        let mut document = Document::open(path.clone())?;
        document.text.push_str("Вторая строка");
        document.save(path.clone())?;

        assert_eq!(
            fs::read_to_string(&path)?,
            "\u{feff}Первая строка\r\nВторая строка"
        );
        assert!(!document.is_dirty());
        Ok(())
    }

    #[test]
    fn save_preserves_changes_from_another_window() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("notes.txt");
        fs::write(&path, "original")?;
        let mut first = Document::open(path.clone())?;
        let mut second = Document::open(path.clone())?;
        first.text = "saved by first window".into();
        first.save(path.clone())?;

        second.text = "unsaved in second window".into();
        assert!(second.save(path.clone()).is_err());
        assert_eq!(fs::read_to_string(path)?, first.text);
        assert!(second.is_dirty());
        Ok(())
    }

    #[test]
    fn undo_redo_and_find_work_with_unicode() {
        let mut document = Document {
            text: "мир и мир".into(),
            ..Document::default()
        };
        document.record_edit();

        let first = document.find("мир", 0).unwrap();
        let second = document.find("мир", first.end).unwrap();
        assert_eq!(&document.text[second.clone()], "мир");
        assert_eq!(document.find("мир", second.end), Some(first));

        document.undo();
        assert!(document.text.is_empty());
        document.redo();
        assert_eq!(document.text, "мир и мир");
    }
}
