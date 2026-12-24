//! The comparison keys of the source paths of one expansion.

use std::{collections::HashMap, path::PathBuf, rc::Rc};

use crate::file_utils::normalize_path_key;

/// [`normalize_path_key`] once per spelling of a path: the collector and the
/// compiler spell the file of a route or a type differently, and every one of
/// them names its file.
pub struct PathKeys<'a> {
    cwd: PathBuf,
    keys: HashMap<&'a str, Rc<str>>,
}

impl<'a> PathKeys<'a> {
    pub fn new() -> Self {
        Self {
            cwd: std::env::current_dir().unwrap_or_default(),
            keys: HashMap::new(),
        }
    }

    pub fn of(&mut self, path: &'a str) -> Rc<str> {
        let key = self.keys.entry(path);
        Rc::clone(key.or_insert_with(|| normalize_path_key(path, &self.cwd).into()))
    }
}
