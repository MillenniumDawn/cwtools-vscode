//! The files of the DLC packs in a game install.
//!
//! The game mounts `dlc/<pack>/<name>.zip` at its root, so `interface/a.gfx` in the archive is
//! `interface/a.gfx` to every script. The path of such a file is the archive's path with that
//! name behind it. The capped readers of this crate open it like a file on disk.
//!
//! Hearts of Iron IV mounts most packs as a folder instead, as `path = dlc/<pack>` in their `.dlc`
//! file says.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use flate2::read::DeflateDecoder;
use rawzip::{
    CompressionMethod, FileReader, RECOMMENDED_BUFFER_SIZE, ZipArchive, ZipFileHeaderRecord,
};

use crate::file_manager::parse_mod_descriptor;

/// The folders with packs. `builtin_dlc` is Europa Universalis IV's.
const PACK_FOLDERS: [&str; 3] = ["dlc", "integrated_dlc", "builtin_dlc"];

pub(crate) struct PackedFile {
    pub(crate) name: String,
    pub(crate) size: u64,
}

fn packs(root: &Path) -> impl Iterator<Item = PathBuf> {
    PACK_FOLDERS
        .iter()
        .flat_map(|folder| sorted_entries(&root.join(folder)))
}

/// The DLC archives of the install at `root`, in the order of the folders with packs, each sorted
/// by path.
pub fn dlc_archives(root: &Path) -> Vec<PathBuf> {
    packs(root)
        .flat_map(|pack| sorted_entries(&pack))
        .filter(|path| {
            is_archive(path) && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
        })
        .collect()
}

/// The packs that the game mounts as a folder, in the same order.
pub fn dlc_folders(root: &Path) -> Vec<PathBuf> {
    let mounts_folder = |file: &PathBuf| {
        file.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dlc"))
            && parse_mod_descriptor(file)
                .is_ok_and(|pack| pack.path.is_some_and(|path| !is_archive(Path::new(&path))))
    };
    packs(root)
        .filter(|pack| sorted_entries(pack).iter().any(mounts_folder))
        .collect()
}

/// What the game calls `dlc/<pack>/<name>`, a path below its root with `/` in it.
pub(crate) fn name_in_pack(path: &str) -> Option<&str> {
    let (folder, rest) = path.split_once('/')?;
    let (_, name) = rest.split_once('/')?;
    is_pack_folder(folder.as_ref()).then_some(name)
}

fn is_pack_folder(name: &std::ffi::OsStr) -> bool {
    PACK_FOLDERS
        .iter()
        .any(|folder| name.eq_ignore_ascii_case(folder))
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
}

fn is_archive(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
}

pub(crate) fn packed_path(archive: &Path, name: &str) -> PathBuf {
    let mut path = archive.to_path_buf();
    path.extend(name.split('/'));
    path
}

/// The DLC archive `path` lies in and the file's name there, or `None` for a file on disk.
pub fn split_packed_path(path: &Path) -> Option<(&Path, String)> {
    let archive = path.ancestors().skip(1).find(|dir| is_dlc_archive(dir))?;
    let name = path.strip_prefix(archive).ok()?.components();
    let name: Option<Vec<&str>> = name
        .map(|part| match part {
            Component::Normal(part) => part.to_str(),
            // `..` leads out of the archive.
            _ => None,
        })
        .collect();
    Some((archive, name?.join("/")))
}

/// Whether `path` is `<pack folder>/<pack>/<name>.zip`, as [`dlc_archives`] lists them. Some other
/// folder may well be called `x.zip`.
fn is_dlc_archive(path: &Path) -> bool {
    is_archive(path)
        && path
            .ancestors()
            .nth(2)
            .and_then(Path::file_name)
            .is_some_and(is_pack_folder)
}

pub(crate) fn packed_files(archive: &Path) -> io::Result<Vec<PackedFile>> {
    let mut files = Vec::new();
    visit_files(archive, |_, record, name| {
        files.push(PackedFile {
            name: name.to_string(),
            size: record.uncompressed_size_hint(),
        });
        Ok(None::<()>)
    })?;
    Ok(files)
}

/// The first `limit` bytes of a file in an archive, or `None` for a path outside of one.
pub(crate) fn read_packed(path: &Path, limit: u64) -> Option<io::Result<Vec<u8>>> {
    let (archive, wanted) = split_packed_path(path)?;
    let bytes = visit_files(archive, |zip, record, name| {
        (name == wanted)
            .then(|| read_record(zip, record, limit))
            .transpose()
    });
    Some(bytes.and_then(|bytes| bytes.ok_or_else(|| io::ErrorKind::NotFound.into())))
}

fn read_record(
    zip: &ZipArchive<FileReader>,
    record: &ZipFileHeaderRecord<'_>,
    limit: u64,
) -> io::Result<Vec<u8>> {
    let entry = zip
        .get_entry(record.wayfinder())
        .map_err(io::Error::other)?;
    let mut bytes = Vec::new();
    let compressed = entry.reader();
    match record.compression_method() {
        CompressionMethod::STORE => entry
            .verifying_reader(compressed)
            .take(limit)
            .read_to_end(&mut bytes),
        CompressionMethod::DEFLATE => entry
            .verifying_reader(DeflateDecoder::new(compressed))
            .take(limit)
            .read_to_end(&mut bytes),
        method => Err(io::Error::other(format!(
            "unsupported compression {method}"
        ))),
    }?;
    Ok(bytes)
}

/// Call `visit` with each file of `archive` and its name, until one returns a value.
fn visit_files<T>(
    archive: &Path,
    mut visit: impl FnMut(
        &ZipArchive<FileReader>,
        &ZipFileHeaderRecord<'_>,
        &str,
    ) -> io::Result<Option<T>>,
) -> io::Result<Option<T>> {
    let mut buffer = vec![0; RECOMMENDED_BUFFER_SIZE];
    let zip = ZipArchive::from_file(File::open(archive)?, &mut buffer).map_err(io::Error::other)?;
    let mut records = zip.entries(&mut buffer);
    while let Some(record) = records.next_entry().map_err(io::Error::other)? {
        // A name that is not UTF-8 cannot be one a script uses.
        let Ok(name) = record.file_path().try_normalize() else {
            continue;
        };
        if !record.is_dir()
            && let Some(found) = visit(&zip, &record, name.as_str())?
        {
            return Ok(Some(found));
        }
    }
    Ok(None)
}
