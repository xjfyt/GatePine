//! Resolve one path component at a time relative to a directory descriptor.
//! O_NOFOLLOW applies to the last component of an openat operation only.
use super::negotiate::{codings, navigation};
use axum::http::{HeaderMap, StatusCode};
use percent_encoding::percent_decode_str;
use rustix::fs::{Mode, OFlags, open, openat};
use std::{
    fs::{File, Metadata},
    io,
    path::Path,
};

const READ: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NOCTTY);
pub(super) const MAX_RELATIVE_PATH: usize = 4096;

fn component(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

pub(super) fn open_dir(root: &Path, mount: &str) -> io::Result<File> {
    let flags = READ | OFlags::DIRECTORY;
    let mut dir = File::from(open(root, flags, Mode::empty())?);
    for name in mount.split('/') {
        if !component(name) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        dir = openat(dir, name, flags, Mode::empty())?.into();
    }
    Ok(dir)
}

pub(super) struct Asset {
    pub file: File,
    pub meta: Metadata,
    pub coding: &'static str,
    pub mime: &'static str,
    pub directory_index: bool,
}

struct Entry {
    parent: File,
    name: String,
    file: File,
    directory_index: bool,
}

fn lookup(base: &File, names: &[String], directory: bool) -> io::Result<Entry> {
    let mut parent = base.try_clone()?;
    let (last, folders) = names
        .split_last()
        .map_or(("index.html", &[][..]), |(s, dirs)| (s.as_str(), dirs));
    for name in folders {
        parent = openat(
            parent,
            name.as_str(),
            READ | OFlags::DIRECTORY,
            Mode::empty(),
        )?
        .into();
    }
    let mut file = File::from(openat(&parent, last, READ, Mode::empty())?);
    let mut name = last;
    let is_dir = file.metadata()?.is_dir();
    if is_dir {
        parent = file;
        name = "index.html";
        file = openat(&parent, name, READ, Mode::empty())?.into();
    } else if directory && !names.is_empty() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(Entry {
        parent,
        name: name.to_owned(),
        file,
        directory_index: names.is_empty() || is_dir,
    })
}

fn regular(file: &File) -> io::Result<Metadata> {
    let meta = file.metadata()?;
    if meta.is_file() {
        Ok(meta)
    } else {
        Err(io::ErrorKind::InvalidInput.into())
    }
}

fn failure(e: io::Error) -> StatusCode {
    match e.kind() {
        io::ErrorKind::OutOfMemory => StatusCode::SERVICE_UNAVAILABLE,
        _ if e.raw_os_error() == Some(libc::EMFILE) || e.raw_os_error() == Some(libc::ENFILE) => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::NOT_FOUND,
    }
}

pub(super) fn resolve(
    root: &Path,
    mount: &str,
    uri: &str,
    headers: &HeaderMap,
    spa: bool,
) -> Result<Asset, StatusCode> {
    let path = uri.strip_prefix('/').ok_or(StatusCode::BAD_REQUEST)?;
    if path.len() > MAX_RELATIVE_PATH || path.starts_with('/') {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut names = Vec::new();
    for item in path.split_terminator('/') {
        let name = percent_decode_str(item)
            .decode_utf8()
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        if !component(&name) || names.len() >= 64 {
            return Err(StatusCode::NOT_FOUND);
        }
        names.push(name.into_owned());
    }
    let base = open_dir(root, mount).map_err(failure)?;
    let entry = match lookup(&base, &names, uri.ends_with('/')) {
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && spa
                && navigation(headers)
                && names.last().is_some_and(|name| !name.contains('.')) =>
        {
            // The SPA entry point belongs to the site root, not the requested path.
            Entry {
                directory_index: false,
                ..lookup(&base, &[], false).map_err(failure)?
            }
        }
        other => other.map_err(failure)?,
    };
    let original = regular(&entry.file).map_err(failure)?;
    let mime = mime_guess::from_path(&entry.name)
        .first_raw()
        .unwrap_or("application/octet-stream");
    for coding in codings(headers) {
        if coding == "identity" {
            return Ok(Asset {
                file: entry.file,
                meta: original,
                coding,
                mime,
                directory_index: entry.directory_index,
            });
        }
        let suffix = if coding == "br" { ".br" } else { ".gz" };
        let path = format!("{}{suffix}", entry.name);
        if let Ok(fd) = openat(&entry.parent, path.as_str(), READ, Mode::empty()) {
            let file = File::from(fd);
            if let Ok(meta) = regular(&file)
                && meta.modified().ok() >= original.modified().ok()
            {
                return Ok(Asset {
                    file,
                    meta,
                    coding,
                    mime,
                    directory_index: entry.directory_index,
                });
            }
        }
    }
    Err(StatusCode::NOT_ACCEPTABLE)
}
