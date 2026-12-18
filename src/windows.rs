// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Keep a local drive, the open file, and its directory entries bound for a read.
//! The index directory also supplies the private ACL for SQLite's sidecars.

mod security;
#[cfg(test)]
mod tests;

use crate::error::{value, Result};
use std::fs::{self, File};
use std::io;
use std::mem::size_of_val;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use windows_sys::Win32::Storage::FileSystem::*;

fn refused() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "Trail requires a regular local path without links")
}

fn local_path(path: &Path) -> io::Result<PathBuf> {
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        if path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))) {
            return Err(refused());
        }
        std::env::current_dir()?.join(path)
    };
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(refused());
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return Err(refused());
    };
    if parts.next() != Some(Component::RootDir) {
        return Err(refused());
    }
    let drive = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: The drive name is a terminated UTF-16 root, never a network path.
    if unsafe { GetDriveTypeW(drive.as_ptr()) } != windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED {
        return Err(refused());
    }
    for part in parts {
        let Component::Normal(name) = part else { return Err(refused()) };
        let name = name.to_str().ok_or_else(refused)?;
        let base = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
        let device = base.strip_prefix("COM").or_else(|| base.strip_prefix("LPT"));
        if name.ends_with(['.', ' '])
            || name.contains([':', '/', '\\', '\0'])
            || matches!(base.as_str(), "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$")
            || device.is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
        {
            return Err(refused());
        }
    }
    Ok(path)
}

/// Open one component only after its parent is pinned. Classify the handle,
/// never the target of a name that might be a junction or another reparse point.
fn component(path: &Path) -> io::Result<(File, fs::Metadata)> {
    let entry = File::options()
        .access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)?;
    let metadata = entry.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(refused());
    }
    Ok((entry, metadata))
}

pub(crate) fn metadata(path: impl AsRef<Path>) -> io::Result<fs::Metadata> {
    let path = path.as_ref();
    let _parents = parents(path, false)?;
    Ok(component(path)?.1)
}

fn directory(path: &Path) -> io::Result<File> {
    let (dir, metadata) = component(path)?;
    metadata.is_dir().then_some(dir).ok_or_else(refused)
}

/// Hold each ancestor without delete sharing. Never follow a junction while
/// stepping to the next component or creating a missing private directory.
pub(crate) fn directories(path: &Path, create: bool) -> io::Result<Vec<File>> {
    let path = local_path(path)?;
    let mut held = Vec::new();
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part.as_os_str());
        if !matches!(part, Component::Normal(_)) {
            continue;
        }
        let handle = match directory(&current) {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                security::create_directory(&current).or_else(|error| {
                    if error.kind() == io::ErrorKind::AlreadyExists {
                        Ok(())
                    } else {
                        Err(error)
                    }
                })?;
                directory(&current)?
            }
            result => result?,
        };
        held.push(handle);
    }
    Ok(held)
}

pub(crate) fn parents(path: &Path, create: bool) -> io::Result<Vec<File>> {
    let path = local_path(path)?;
    directories(path.parent().ok_or_else(refused)?, create)
}

pub(crate) fn private_file(path: &Path) -> io::Result<File> {
    let _parents = parents(path, false)?;
    security::create_file(path)
}

pub(crate) fn source(path: &Path) -> io::Result<File> {
    let _parents = parents(path, false)?;
    let file = File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)?;
    let m = file.metadata()?;
    if !m.is_file() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(refused());
    }
    Ok(file)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Revision {
    volume: u64,
    id: u128,
    length: u64,
    modified: i64,
    changed: i64,
}

impl Revision {
    pub(crate) fn read(file: &File) -> io::Result<Self> {
        let mut id = FILE_ID_INFO::default();
        let mut times = FILE_BASIC_INFO::default();
        let mut stats = FILE_STANDARD_INFO::default();
        let h = file.as_raw_handle();
        // SAFETY: Each query uses the corresponding structure and writable byte
        // count. The handle remains open through all three calls.
        unsafe {
            if GetFileInformationByHandleEx(h, FileIdInfo, (&raw mut id).cast(), size_of_val(&id) as u32) == 0
                || GetFileInformationByHandleEx(h, FileBasicInfo, (&raw mut times).cast(), size_of_val(&times) as u32) == 0
                || GetFileInformationByHandleEx(h, FileStandardInfo, (&raw mut stats).cast(), size_of_val(&stats) as u32) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        if stats.NumberOfLinks != 1 || stats.DeletePending || id.FileId.Identifier == [0; 16] {
            return Err(refused());
        }
        Ok(Self {
            volume: id.VolumeSerialNumber,
            id: u128::from_le_bytes(id.FileId.Identifier),
            length: stats.EndOfFile.try_into().map_err(|_| refused())?,
            modified: times.LastWriteTime,
            changed: times.ChangeTime,
        })
    }

    pub(crate) fn length(&self) -> u64 {
        self.length
    }

    pub(crate) fn signature(&self) -> (String, String, i64, String) {
        let nanos = (i128::from(self.modified) - 116_444_736_000_000_000) * 100;
        (self.volume.to_string(), self.id.to_string(), self.length as i64, nanos.to_string())
    }

    pub(crate) fn unchanged(&self, path: &Path, open: &File, allow_append: bool) -> io::Result<bool> {
        let named = Self::read(&source(path)?)?;
        Ok(named == Self::read(open)?
            && (self == &named || (allow_append && self.volume == named.volume && self.id == named.id && self.length < named.length)))
    }
}

pub(crate) struct Database {
    pub file: File,
    _parents: Vec<File>,
    sidecars: Vec<(&'static str, File)>,
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn checked_sidecar(path: &Path) -> io::Result<File> {
    let active = source(path)?;
    Revision::read(&active)?;
    security::private(&active, false)?;
    Ok(active)
}

impl Database {
    /// Elevated Windows logins can assign a group owner to files made with
    /// default security. Only after checking the index header, reserve SQLite's
    /// two WAL names with the same explicit owner as the database. Never change
    /// an existing file. Pin and validate either winner until SQLite opens it.
    pub(crate) fn prepare_wal(&mut self, path: &Path) -> io::Result<()> {
        for suffix in ["-wal", "-shm"] {
            if self.sidecars.iter().any(|(key, _)| *key == suffix) {
                continue;
            }
            let name = sidecar(path, suffix);
            let reservation = match security::create_sidecar(&name) {
                Ok(created) => Some(created),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => None,
                Err(e) => return Err(e),
            };
            self.sidecars.push((suffix, checked_sidecar(&name)?));
            drop(reservation);
        }
        Ok(())
    }
}

pub(crate) fn database(path: &Path, create: bool) -> Result<Database> {
    let parents = parents(path, create)?;
    security::private(parents.last().ok_or_else(refused)?, true)?;
    let mut sidecars = Vec::new();
    for suffix in ["-journal", "-wal", "-shm"] {
        match checked_sidecar(&sidecar(path, suffix)) {
            Ok(file) => sidecars.push((suffix, file)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    let file = match source(path) {
        Err(err) if create && err.kind() == io::ErrorKind::NotFound => {
            if !sidecars.is_empty() {
                return value("Refusing to initialize a Trail database beside an existing SQLite journal");
            }
            crate::index::create_database(path)?;
            source(path)?
        }
        result => result?,
    };
    Revision::read(&file)?;
    security::private(&file, false)?;
    Ok(Database {
        file,
        _parents: parents,
        sidecars,
    })
}
