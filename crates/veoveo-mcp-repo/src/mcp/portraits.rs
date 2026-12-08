//! A published robot's gallery cover is the actual image in its source manifest.
use std::{collections::BTreeMap, time::Duration};

use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use veoveo_types::Sha256Digest;

use crate::{
    contract::{FilePath, RepositoryId, Revision},
    hub::{FileAt, Reader},
    index::{Index, is_portrait},
};

const MANIFEST_BYTES: u64 = 256 * 1024;
const PORTRAIT_BYTES: u64 = 2 * 1024 * 1024;
const CHECK_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Deserialize)]
struct Source {
    entry: FilePath,
    files: BTreeMap<FilePath, SourceFile>,
    preview: Preview,
}

#[derive(Deserialize)]
struct SourceFile {
    bytes: Option<u64>,
    sha256: String,
}

#[derive(Deserialize)]
struct Preview {
    model: PreviewArtifact,
    thumbnail: PreviewArtifact,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewArtifact {
    artifact_id: String,
}

fn join(folder: &str, path: &str) -> Option<FilePath> {
    if folder.is_empty() {
        FilePath::parse(path).ok()
    } else {
        FilePath::parse(format!("{folder}/{path}")).ok()
    }
}

fn candidate(bytes: &[u8]) -> Option<(FilePath, SourceFile)> {
    let source: Source = serde_json::from_slice(bytes).ok()?;
    if !std::path::Path::new(source.entry.as_str())
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("urdf"))
        || !source.files.contains_key(&source.entry)
        || source.preview.model.artifact_id.is_empty()
        || source.preview.thumbnail.artifact_id.is_empty()
    {
        return None;
    }
    let mut pictures = source.files.into_iter().filter(|(path, file)| {
        is_portrait(path.as_str())
            && file
                .bytes
                .is_some_and(|bytes| (1..=PORTRAIT_BYTES).contains(&bytes))
    });
    let candidate = pictures.next()?;
    pictures.next().is_none().then_some(candidate)
}

fn matches_source(file: &SourceFile, bytes: &[u8]) -> bool {
    file.bytes == Some(bytes.len() as u64)
        && Sha256Digest::from_bytes(Sha256::digest(bytes).into()).hex() == file.sha256
}

async fn verified(
    reader: &Reader,
    repository: &RepositoryId,
    index: &Index,
    folder: &str,
) -> Option<FilePath> {
    let revision = Revision::parse(index.revision()?).ok()?;
    let manifest = join(folder, "SOURCE.json")?;
    let FileAt::Bytes(bytes) = reader
        .file_at(repository, &revision, &manifest, MANIFEST_BYTES)
        .await
        .ok()?
    else {
        return None;
    };
    let (name, file) = candidate(&bytes)?;
    let path = join(folder, name.as_str())?;
    index.exact_file(path.as_str())?;
    let FileAt::Bytes(bytes) = reader
        .file_at(repository, &revision, &path, PORTRAIT_BYTES)
        .await
        .ok()?
    else {
        return None;
    };
    matches_source(&file, &bytes).then_some(path)
}

pub(super) async fn cover(
    reader: &Reader,
    repository: &RepositoryId,
    index: &Index,
    folder: &str,
) -> Vec<String> {
    let mut cover = index.cover_of(folder);
    if index.could_have_portrait(folder) {
        if let Ok(Some(path)) =
            tokio::time::timeout(CHECK_TIMEOUT, verified(reader, repository, index, folder)).await
        {
            return vec![path.as_str().to_owned()];
        }
        cover.retain(|path| {
            let parent = path.rsplit_once('/').map_or("", |(folder, _)| folder);
            parent != folder || !is_portrait(path.rsplit('/').next().unwrap_or_default())
        });
    }
    cover
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_only_local_portrait_must_match_the_bound_source() {
        let picture = b"picture";
        let digest = Sha256Digest::from_bytes(Sha256::digest(picture).into());
        let mut manifest = serde_json::json!({
            "entry": "urdf/robot.urdf",
            "files": {
                "urdf/robot.urdf": {"sha256":"robot"},
                "meshes/texture.png": {"bytes":2,"sha256":"texture"},
                "gallery.png": {"bytes":picture.len(),"sha256":digest.hex()}
            },
            "preview": {
                "thumbnail":{"artifactId":"thumbnail"},
                "model":{"artifactId":"model"}
            }
        });
        let (path, file) = candidate(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert_eq!(path.as_str(), "gallery.png");
        assert!(matches_source(&file, picture));
        assert!(!matches_source(&file, b"changed"));
        manifest["files"]["second.jpg"] = serde_json::json!({"bytes":2,"sha256":"other"});
        assert!(candidate(&serde_json::to_vec(&manifest).unwrap()).is_none());
    }
}
