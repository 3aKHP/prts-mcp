use crate::storage::{DirectoryStore, JsonStore, StoreError};
use std::path::PathBuf;
use std::sync::Arc;

/// Keep absence distinct from I/O failure until the domain selects its
/// wording. Tool entry points handle absent roots with the configured path.
pub(super) enum ExcelFileError {
    Unavailable,
    Missing(PathBuf),
    Storage(StoreError),
}

impl ExcelFileError {
    pub(super) fn message(self, label: &str) -> String {
        match self {
            Self::Unavailable => format!("{label}数据暂不可用。"),
            Self::Missing(path) => format!(
                "{label}数据文件不存在：{}。数据目录可能为空，或挂载路径有误（GAMEDATA_PATH 应指向游戏数据根目录）。",
                path.display()
            ),
            Self::Storage(error) => error.to_string(),
        }
    }
}

/// The dynamic data view: what each dataset should actually read right now.
/// `datasets` is the per-generation parsed-table cache (TS datasetAccess
/// slots keyed by activation generation): swapping the view swaps the cache,
/// releasing the old generation's parsed tables with the last reference.
#[derive(Clone)]
pub struct DataView {
    pub excel_root: Option<PathBuf>,
    pub levels_root: Option<PathBuf>,
    pub story_zip: Option<PathBuf>,
    pub(crate) excel_zip: Option<Arc<crate::storage::ZipDirectoryBackend>>,
    pub(crate) levels_zip: Option<Arc<crate::storage::ZipDirectoryBackend>>,
    pub datasets: Arc<crate::domain::datasets::Datasets>,
    pub database: Option<Arc<crate::storage::sqlite::GameDb>>,
}

impl DataView {
    pub(crate) fn with_lineage(
        mut self,
        lineage: Arc<crate::domain::datasets::LineageToken>,
        generation: u64,
    ) -> Self {
        self.datasets = Arc::new(crate::domain::datasets::Datasets::with_lineage_token(
            lineage, generation,
        ));
        self
    }

    pub(crate) fn unavailable() -> Self {
        Self {
            excel_root: None,
            levels_root: None,
            story_zip: None,
            excel_zip: None,
            levels_zip: None,
            datasets: Arc::new(crate::domain::datasets::Datasets::new()),
            database: None,
        }
    }

    pub fn from_database(
        db: Arc<crate::storage::sqlite::GameDb>,
        excel: PathBuf,
        levels: PathBuf,
    ) -> Result<Self, String> {
        let has = |key| db.metadata(key).map(|value| value.as_deref() == Some("1"));
        Ok(Self {
            excel_root: has("excel_available")?.then_some(excel),
            levels_root: has("levels_available")?.then_some(levels),
            story_zip: has("story_available")?.then(|| db.path.clone()),
            excel_zip: None,
            levels_zip: None,
            datasets: Arc::new(crate::domain::datasets::Datasets::new()),
            database: Some(db),
        })
    }

    pub fn effective_backend(&self) -> &'static str {
        if self.database.is_some() {
            "sqlite"
        } else if self.excel_root.is_some()
            || self.levels_root.is_some()
            || self.story_zip.is_some()
        {
            "json"
        } else {
            "unavailable"
        }
    }

    pub fn database(&self) -> Option<Arc<crate::storage::sqlite::GameDb>> {
        self.database.clone()
    }

    pub fn story_store(&self) -> Option<crate::storage::ZipStore> {
        Some(match &self.database {
            Some(db) => crate::storage::ZipStore::from_database(Arc::clone(db)),
            None => crate::storage::ZipStore::new(self.story_zip.as_ref()?),
        })
    }

    pub fn excel_store(&self) -> Option<crate::storage::DirectoryStore> {
        let root = self.excel_root.clone()?;
        Some(match (&self.database, &self.excel_zip) {
            (Some(db), _) => {
                crate::storage::DirectoryStore::database(root, Arc::clone(db), "excel")
            }
            (None, Some(zip)) => crate::storage::DirectoryStore::from_zip_backend(
                root,
                Arc::clone(zip),
                "zh_CN/gamedata/excel/",
            ),
            (None, None) => crate::storage::DirectoryStore::new(root),
        })
    }

    pub(super) fn has_excel_file(&self, file: &str) -> Result<bool, String> {
        match self.require_excel_file(file) {
            Ok(_) => Ok(true),
            Err(ExcelFileError::Unavailable | ExcelFileError::Missing(_)) => Ok(false),
            Err(ExcelFileError::Storage(err)) => Err(err.to_string()),
        }
    }

    pub(super) fn require_excel_file(&self, file: &str) -> Result<DirectoryStore, ExcelFileError> {
        let store = self.excel_store().ok_or(ExcelFileError::Unavailable)?;
        if !store.exists(file).map_err(ExcelFileError::Storage)? {
            return Err(ExcelFileError::Missing(
                store.resolve(file).map_err(ExcelFileError::Storage)?,
            ));
        }
        Ok(store)
    }

    pub fn levels_store(&self) -> Option<crate::storage::DirectoryStore> {
        let root = self.levels_root.as_ref()?;
        Some(match (&self.database, &self.levels_zip) {
            (Some(db), _) => crate::storage::DirectoryStore::database(
                root.join("zh_CN/gamedata/levels"),
                Arc::clone(db),
                "levels",
            ),
            (None, Some(zip)) => crate::storage::DirectoryStore::from_zip_backend(
                root.clone(),
                Arc::clone(zip),
                "zh_CN/gamedata/levels/",
            ),
            (None, None) => crate::storage::DirectoryStore::new(root.join("zh_CN/gamedata/levels")),
        })
    }
}
