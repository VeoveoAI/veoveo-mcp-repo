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
    model: Option<PreviewArtifact>,
    thumbnail: PreviewArtifact,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewArtifact {
    artifact_id: String,
    sha256: Option<String>,
}

fn join(folder: &str, path: &str) -> Option<FilePath> {
    if folder.is_empty() {
        FilePath::parse(path).ok()
    } else {
        FilePath::parse(format!("{folder}/{path}")).ok()
    }
}

fn candidate(bytes: &[u8]) -> Option<(FilePath, FilePath, SourceFile)> {
    let source: Source = serde_json::from_slice(bytes).ok()?;
    if !std::path::Path::new(source.entry.as_str())
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("urdf"))
        || !source.files.contains_key(&source.entry)
        || source.preview.thumbnail.artifact_id.is_empty()
    {
        return None;
    }
    let thumbnail_digest = match source.preview.thumbnail.sha256 {
        Some(digest) => Some(Sha256Digest::from_hex(digest).ok()?),
        None => {
            source
                .preview
                .model
                .filter(|model| !model.artifact_id.is_empty())?;
            None
        }
    };
    let mut pictures = source.files.into_iter().filter(|(path, file)| {
        is_portrait(path.as_str())
            && file
                .bytes
                .is_some_and(|bytes| (1..=PORTRAIT_BYTES).contains(&bytes))
            && Sha256Digest::from_hex(&file.sha256).is_ok_and(|digest| {
                thumbnail_digest
                    .as_ref()
                    .is_none_or(|thumb| thumb == &digest)
            })
    });
    let (path, file) = pictures.next()?;
    pictures
        .next()
        .is_none()
        .then_some((source.entry, path, file))
}

fn matches_source(file: &SourceFile, bytes: &[u8]) -> bool {
    (bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.starts_with(b"\xff\xd8\xff"))
        && file.bytes == Some(bytes.len() as u64)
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
    let (entry, name, file) = candidate(&bytes)?;
    let entry = join(folder, entry.as_str())?;
    index.exact_file(entry.as_str())?;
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

    fn local_manifest() -> (serde_json::Value, &'static [u8], Sha256Digest) {
        let picture = b"\x89PNG\r\n\x1a\nfixture";
        let digest = Sha256Digest::from_bytes(Sha256::digest(picture).into());
        let manifest = serde_json::json!({
            "entry": "urdf/robot.urdf",
            "files": {
                "urdf/robot.urdf": {"sha256":"robot"},
                "meshes/texture.png": {"bytes":2,"sha256":"texture"},
                "gallery.png": {"bytes":picture.len(),"sha256":digest.hex()}
            },
            "preview": { "thumbnail":{"artifactId":"thumbnail"} }
        });
        (manifest, picture, digest)
    }

    #[test]
    fn a_thumbnail_digest_selects_the_declared_image_without_a_model_artifact() {
        let (mut manifest, picture, digest) = local_manifest();
        let other_digest = "a".repeat(64);
        manifest["preview"]["thumbnail"]["sha256"] = serde_json::json!(digest.hex());
        manifest["files"]["second.jpg"] = serde_json::json!({"bytes":2,"sha256":other_digest});
        let (entry, path, file) = candidate(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert_eq!(entry.as_str(), "urdf/robot.urdf");
        assert_eq!(path.as_str(), "gallery.png");
        assert!(matches_source(&file, picture));
        assert!(!matches_source(&file, b"\x89PNG\r\n\x1a\nchanged"));

        manifest["preview"]["thumbnail"]["sha256"] = serde_json::json!("f".repeat(64));
        manifest["files"]["mesh.stl"] = serde_json::json!({"bytes":3,"sha256":"f".repeat(64)});
        assert!(candidate(&serde_json::to_vec(&manifest).unwrap()).is_none());
    }

    #[test]
    fn a_legacy_artifact_pair_must_have_one_local_portrait() {
        let (mut manifest, _, _) = local_manifest();
        assert!(candidate(&serde_json::to_vec(&manifest).unwrap()).is_none());
        manifest["preview"]["model"] = serde_json::json!({"artifactId":"model"});
        let (_, path, _) = candidate(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert_eq!(path.as_str(), "gallery.png");
        manifest["files"]["second.jpg"] = serde_json::json!({"bytes":2,"sha256":"a".repeat(64)});
        assert!(candidate(&serde_json::to_vec(&manifest).unwrap()).is_none());
    }
}
