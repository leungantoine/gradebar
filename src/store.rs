use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use fs2::FileExt;
use serde::{Serialize, de::DeserializeOwned};
use tempfile::NamedTempFile;

use crate::{
    error::{Error, Result, message},
    model::State,
};

pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn user() -> Result<Self> {
        let path = env::var_os("XDG_DATA_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                env::var_os("HOME")
                    .filter(|s| !s.is_empty())
                    .map(|home| PathBuf::from(home).join(".local/share"))
            })
            .ok_or_else(|| message("Could not locate the local grade cache."))?;
        Ok(Self {
            root: path.join("gradebar"),
        })
    }

    fn ensure(&self) -> io::Result<()> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.root)
    }

    pub fn lock(&self, name: &str, wait: bool) -> Result<File> {
        self.ensure()?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(self.root.join(name))?;
        let result = if wait {
            FileExt::lock_exclusive(&file)
        } else {
            FileExt::try_lock_exclusive(&file)
        };
        match result {
            Ok(()) => Ok(file),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Err(Error::Busy),
            Err(error) => Err(error.into()),
        }
    }

    pub fn read(&self) -> Result<State> {
        let mut state: State = read_json(
            &self.root.join("state.json"),
            "Could not read the local Gradebar cache.",
        )?
        .unwrap_or_default();
        state.normalize_portal_labels();
        Ok(state)
    }

    pub fn save(&self, state: &State) -> Result<()> {
        self.ensure()?;
        self.write("state.json", state)
    }

    pub fn forget(&self) -> Result<()> {
        match fs::remove_file(self.root.join("state.json")) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn automatic(&self) -> Result<bool> {
        #[derive(serde::Deserialize)]
        struct Preferences {
            auto_refresh: Option<bool>,
        }
        let preferences: Option<Preferences> = read_json(
            &self.root.join("preferences.json"),
            "Could not read the automatic refresh setting.",
        )?;
        Ok(preferences.and_then(|p| p.auto_refresh).unwrap_or(true))
    }

    pub fn toggle_automatic(&self) -> Result<bool> {
        let _lock = self.lock("preferences.lock", false)?;
        let enabled = !self.automatic()?;
        self.write(
            "preferences.json",
            &serde_json::json!({"auto_refresh": enabled}),
        )?;
        Ok(enabled)
    }

    fn write(&self, name: &str, data: &impl Serialize) -> Result<()> {
        let mut file = NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(&mut file, data)
            .map_err(|_| message("Could not write the Gradebar cache."))?;
        file.as_file().sync_all()?;
        file.persist(self.root.join(name))
            .map_err(|error| error.error)?;
        Ok(())
    }
}

fn read_json<T: DeserializeOwned>(path: &Path, invalid: &str) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(data) => serde_json::from_slice(&data)
            .map(Some)
            .map_err(|_| message(invalid)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
