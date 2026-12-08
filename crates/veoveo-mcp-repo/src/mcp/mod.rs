//! One typed route table binds requests, outputs, discovery and current permissions.
mod declarations;
mod portraits;
mod requirements;
mod setup;

use futures::{StreamExt as _, TryStreamExt as _};
use rmcp::{ErrorData as McpError, RoleServer, service::RequestContext};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock, Mutex},
};
use veoveo_hub_sdk::{
    apps::{AppHtml, AppUri, UiVisibility},
    calls::ToolCall,
    hosting::{
        AppBuilder, ClientContext, DomainServer, RoutePolicy, Routes, ToolError, hub_identity,
    },
    server_contract::McpServerSetup,
};
use veoveo_mcp_thumb::contract as thumb;

use crate::{
    activity::{Activities, Place, READS_AT_ONCE as PUSH_READS_AT_ONCE, branch_rows, push_of},
    contract::{
        Activity, ActivityRequest, BranchName, Browse, BrowseItem, BrowseRequest, ChangeAction,
        ChangeKind, Changes, ChangesRequest, Cover, Covers, CoversRequest, DEFAULT_BRANCH,
        EntryType, FileDiff, FileDiffRequest, FileEntry, FileListing, FilePath, FileThumbnail,
        FileThumbnails, LinkPushes, LinkPushesRequest, ListFilesRequest, MOST_AT_ONCE,
        MOST_ON_A_PAGE, MOST_SUMMARIES, PagePicture, ReadyThumbnail, RepoPermission, RepositoryId,
        RepositorySummary, Revision, Summaries, SummariesRequest, Summary, ThumbnailRequest,
        ThumbnailSize, ThumbnailsRequest,
    },
    hub::{EntryKind, FileAt, Hub, HubError, Reader},
    index::{Index, Indexes, Item, is_stage, picture_rank},
    pictures::{Kept, Pictures},
};

pub use declarations::{REGISTRATION, registration};
pub use requirements::AUTHORIZATION;
pub use setup::RepoContract;
use setup::SERVER_SETUP;

/// The App's address.
pub const APP_URI: &str = "ui://repo/activity";
/// The App's programmatic resource name.
const APP_NAME: &str = "activity";
/// The App's title.
const APP_TITLE: &str = "Repo";
/// How many items a page holds unless asked.
const PAGE: u32 = 60;
/// How many reads one call makes at once.
const READS_AT_ONCE: usize = 8;
/// The most base64 one page answers, well inside an MCP response. A page's other pictures are asked
/// for afterwards.
const MOST_PAGE_BYTES: usize = 3 * 1024 * 1024;
/// How many pictures are drawn ahead at once.
const DRAWN_AHEAD: usize = 4;
/// What the App adds to the gallery: the viewer, its look, and what a gallery of Lore is.
const VIEWER: &str = include_str!("../../assets/viewer.js");
const VIEWER_STYLE: &str = include_str!("../../assets/viewer.css");
const GALLERY_ADAPTER: &str = include_str!("../../assets/repositories.js");
/// How many pushes a page holds unless asked.
const PUSHES: u32 = 30;
/// The most pushes a page holds.
const MOST_PUSHES: u32 = 50;
/// The most pushes shown of what a link's move brought in.
const MOST_LINK_PUSHES: usize = 20;
/// The most files a summary shows pictures of.
const SUMMARY_PICTURES: usize = 3;
/// The most of either side of a file that a diff reads.
const MOST_DIFF_FILE: u64 = 1024 * 1024;
/// The most of a diff that is answered.
const MOST_DIFF: usize = 256 * 1024;
/// How far into a file a NUL says it holds no text.
const TEXT_SNIFF: usize = 8192;

pub fn force_setup() {
    LazyLock::force(&SERVER_SETUP);
}

/// The App's document.
pub fn app_document() -> std::io::Result<AppHtml> {
    let style = serde_json::to_string(VIEWER_STYLE).map_err(std::io::Error::other)?;
    let adapter = format!("const VIEWER_STYLE = {style};\n{VIEWER}\n{GALLERY_ADAPTER}");
    AppHtml::load(&veoveo_hub_ui::gallery_file(APP_TITLE, &adapter)?)
}

#[derive(Clone)]
pub struct RepoMcp {
    hub: Hub,
    app: AppHtml,
    indexes: Indexes,
    pictures: Pictures,
    filling: Arc<Mutex<Filling>>,
    activities: Activities,
}

/// Which revisions' pictures are being drawn ahead, and which are done.
#[derive(Default)]
struct Filling {
    running: HashSet<(RepositoryId, String)>,
    finished: HashSet<(RepositoryId, String)>,
}

impl RepoMcp {
    /// Pictures it is handed are kept under `pictures`.
    pub fn new(hub: Hub, pictures: std::path::PathBuf) -> std::io::Result<Self> {
        Ok(Self {
            hub,
            app: app_document()?,
            indexes: Indexes::default(),
            pictures: Pictures::new(pictures)?,
            filling: Arc::default(),
            activities: Activities::default(),
        })
    }

    fn reader(&self, context: &RequestContext<RoleServer>) -> Result<Reader, McpError> {
        let identity = hub_identity(context)?;
        Ok(Reader {
            hub: self.hub.clone(),
            client: context.client()?,
            profile: identity.profile,
        })
    }

    async fn list_files(
        &self,
        request: ListFilesRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<FileListing, ToolError> {
        let reader = self.reader(&context)?;
        let Some(repository) = request.repository else {
            let mut repositories = reader
                .repositories()
                .await
                .map_err(|error| refused("listing your repositories", &error))?;
            repositories.sort_by_key(|repository| repository.name.to_lowercase());
            return Ok(FileListing {
                repositories: repositories
                    .into_iter()
                    .map(|repository| RepositorySummary {
                        id: repository.id,
                        name: repository.name,
                    })
                    .collect(),
                repository: None,
                branch: None,
                path: None,
                entries: vec![],
            });
        };
        let branch = match request.branch {
            Some(branch) => branch,
            None => BranchName::parse(DEFAULT_BRANCH).expect("the default branch's name"),
        };
        let listing = reader
            .listing(&repository, &branch, request.path.as_ref())
            .await
            .map_err(|error| refused("listing the folder", &error))?;
        let mut entries: Vec<FileEntry> = listing
            .entries
            .into_iter()
            .map(|entry| FileEntry {
                name: entry.name,
                entry_type: match entry.kind {
                    EntryKind::File => EntryType::File,
                    EntryKind::Directory => EntryType::Directory,
                    EntryKind::Link => EntryType::Link,
                },
                size: entry.size,
            })
            .collect();
        entries.sort_by_key(|entry| {
            (
                entry.entry_type != EntryType::Directory,
                entry.name.to_lowercase(),
            )
        });
        Ok(FileListing {
            repositories: vec![],
            repository: Some(repository),
            branch: Some(branch),
            path: request.path,
            entries,
        })
    }

    /// One page of what a repository holds, or of the repositories, with the pictures of what is
    /// on it that are ready, so that a screen is one request.
    async fn browse(
        &self,
        request: BrowseRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<Browse, ToolError> {
        let branch = branch_or_default(request.branch);
        if let Some(path) = request.file {
            let repository = request.repository.ok_or_else(|| {
                ToolError::Rejected("an exact file needs a repository".to_owned())
            })?;
            let reader = self.reader(&context)?;
            let index = self
                .indexes
                .at_tip(&reader, &repository, &branch)
                .await
                .map_err(|error| refused("reading the repository", &error))?;
            let items: Vec<_> = index
                .exact_file(path.as_str())
                .as_ref()
                .map(browse_item)
                .into_iter()
                .collect();
            let repository_name = reader
                .repositories()
                .await
                .ok()
                .and_then(|entries| entries.into_iter().find(|entry| entry.id == repository))
                .map(|entry| entry.name);
            return Ok(Browse {
                total: items.len() as u64,
                items,
                revision: index.revision().map(str::to_owned),
                repository_name,
                ..Default::default()
            });
        }
        let limit = request.limit.unwrap_or(PAGE).clamp(1, MOST_ON_A_PAGE) as usize;
        let offset = match request.cursor.as_deref() {
            None => 0,
            Some(cursor) => cursor
                .parse()
                .map_err(|_| ToolError::Rejected("not a page of this listing".to_owned()))?,
        };
        let search = request
            .search
            .as_deref()
            .map(str::trim)
            .filter(|search| !search.is_empty());
        let reader = self.reader(&context)?;
        let mut filling = false;
        let mut revision = None;
        let (items, total, wanted) = match request.repository {
            None => {
                let mut repositories = reader
                    .repositories()
                    .await
                    .map_err(|error| refused("listing your repositories", &error))?;
                repositories.sort_by_key(|repository| repository.name.to_lowercase());
                if let Some(search) = search {
                    let search = search.to_lowercase();
                    repositories
                        .retain(|repository| repository.name.to_lowercase().contains(&search));
                }
                let total = repositories.len();
                let mut wanted = Vec::new();
                let items = repositories
                    .into_iter()
                    .skip(offset)
                    .take(limit)
                    .map(|repository| {
                        let known = self.indexes.latest(&repository.id, &branch);
                        let cover = known
                            .as_ref()
                            .filter(|index| !index.could_have_portrait(""))
                            .map(|index| files(&index.cover_of("")));
                        if let (Some(index), Some(cover)) = (&known, &cover) {
                            for path in cover {
                                wanted.push((repository.id.clone(), index.clone(), path.clone()));
                            }
                        }
                        BrowseItem {
                            name: repository.name,
                            repository: Some(repository.id),
                            path: None,
                            entry_type: EntryType::Directory,
                            size: None,
                            stage: None,
                            cover,
                        }
                    })
                    .collect();
                (items, total, wanted)
            }
            Some(repository) => {
                let index = self
                    .indexes
                    .at_tip(&reader, &repository, &branch)
                    .await
                    .map_err(|error| refused("reading the repository", &error))?;
                filling = self.fill(&reader, &repository, &index);
                if request.with_revision {
                    revision = index.revision().map(str::to_owned);
                }
                let folder = request.path.as_ref().map_or("", FilePath::as_str);
                let (files_on_page, total) = match search {
                    Some(search) => index.search(folder, search, offset, limit),
                    None => index.page(folder, offset, limit),
                }
                .ok_or_else(|| ToolError::Rejected("this folder is not there".to_owned()))?;
                let items: Vec<BrowseItem> = {
                    let (reader, repository, index) = (&reader, &repository, &index);
                    let defer_portraits = request.with_revision;
                    futures::stream::iter(files_on_page)
                        .map(|item| async move {
                            let mut browsed = browse_item(&item);
                            if browsed.entry_type == EntryType::Directory
                                && index.could_have_portrait(&item.path)
                            {
                                browsed.cover = if defer_portraits {
                                    None
                                } else {
                                    Some(files(
                                        &portraits::cover(reader, repository, index, &item.path)
                                            .await,
                                    ))
                                };
                            }
                            browsed
                        })
                        .buffered(READS_AT_ONCE)
                        .collect()
                        .await
                };
                let mut wanted = Vec::new();
                for browsed in &items {
                    let shows = match (&browsed.entry_type, &browsed.stage, &browsed.cover) {
                        (EntryType::File, _, _) => browsed.path.clone().into_iter().collect(),
                        (_, Some(stage), _) => vec![stage.clone()],
                        (_, None, Some(cover)) => cover.clone(),
                        _ => Vec::new(),
                    };
                    for path in shows {
                        wanted.push((repository.clone(), index.clone(), path));
                    }
                }
                (items, total, wanted)
            }
        };
        let end = offset.saturating_add(limit);
        Ok(Browse {
            items,
            total: total as u64,
            next: (end < total).then(|| end.to_string()),
            pictures: self.page_pictures(wanted).await,
            filling,
            revision,
            repository_name: None,
        })
    }

    /// Draws what a gallery of this revision will ask for, ahead of anyone asking, as the person
    /// browsing, so Lore and each server's rules still decide. It lasts as long as their token: a
    /// later request of anyone browsing starts it again from what is not kept yet. Says whether it
    /// is under way.
    fn fill(&self, reader: &Reader, repository: &RepositoryId, index: &Arc<Index>) -> bool {
        let Some(revision) = index
            .revision()
            .and_then(|value| Revision::parse(value).ok())
        else {
            return false;
        };
        let key = (repository.clone(), revision.as_str().to_owned());
        {
            let mut filling = self.filling.lock().unwrap_or_else(|held| held.into_inner());
            if filling.finished.contains(&key) {
                return false;
            }
            if !filling.running.insert(key.clone()) {
                return true;
            }
        }
        let (domain, reader, repository, branch, index) = (
            self.clone(),
            reader.clone(),
            repository.clone(),
            revision.as_branch(),
            index.clone(),
        );
        tokio::spawn(async move {
            let done = domain
                .draw_ahead(&reader, &repository, &branch, &index)
                .await;
            let mut filling = domain
                .filling
                .lock()
                .unwrap_or_else(|held| held.into_inner());
            filling.running.remove(&key);
            if done {
                filling.finished.insert(key);
            }
        });
        true
    }

    /// Whether everything got an answer. A failed call ends it: the token has likely run out.
    async fn draw_ahead(
        &self,
        reader: &Reader,
        repository: &RepositoryId,
        branch: &BranchName,
        index: &Index,
    ) -> bool {
        let drawn = futures::stream::iter(index.pictured().into_iter().map(Ok::<_, ()>))
            .try_for_each_concurrent(DRAWN_AHEAD, |path| async move {
                let (Some(key), Ok(file)) = (
                    index.picture_key(&path),
                    thumb::FilePath::parse(path.as_str()),
                ) else {
                    return Ok(());
                };
                if self.pictures.get(&key).await.is_some() {
                    return Ok(());
                }
                let (Ok(from), Ok(on)) = (
                    thumb::RepositoryId::parse(repository.as_str()),
                    thumb::BranchName::parse(branch.as_str()),
                ) else {
                    return Err(());
                };
                let answer = reader
                    .client
                    .call(thumb::ThumbnailRequest {
                        source: thumb::FileSource::Lore {
                            repository: from,
                            branch: on,
                            path: file,
                        },
                        size: thumb::ThumbnailSize::Small,
                    })
                    .await
                    .map_err(|error| {
                        tracing::debug!(%error, "a picture was not drawn ahead");
                    })?;
                self.pictures
                    .keep(&key, &kept_of(answer.media_type, answer.data))
                    .await;
                Ok(())
            })
            .await;
        drawn.is_ok()
    }

    /// What is kept of what a page shows.
    async fn page_pictures(
        &self,
        wanted: Vec<(RepositoryId, Arc<Index>, FilePath)>,
    ) -> Vec<PagePicture> {
        let found: Vec<_> = futures::stream::iter(wanted)
            .map(|(repository, index, path)| async move {
                let key = index.picture_key(path.as_str())?;
                let kept = self.pictures.get(&key).await?;
                Some((repository, path, kept))
            })
            .buffered(READS_AT_ONCE)
            .collect()
            .await;
        let mut left = MOST_PAGE_BYTES;
        found
            .into_iter()
            .flatten()
            .filter_map(|(repository, path, kept)| {
                let (media_type, data) = match kept {
                    Kept::Nothing => (None, None),
                    Kept::Picture { media_type, data } => {
                        left = left.checked_sub(data.len())?;
                        (Some(media_type), Some(data))
                    }
                };
                Some(PagePicture {
                    repository,
                    path,
                    media_type,
                    data,
                })
            })
            .collect()
    }

    /// What shows each folder on its card, which this server decides, so a page never searches.
    async fn covers(
        &self,
        request: CoversRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<Covers, ToolError> {
        if request.folders.len() > MOST_AT_ONCE {
            return Err(ToolError::Rejected(format!(
                "at most {MOST_AT_ONCE} folders at a time"
            )));
        }
        let branch = branch_or_default(request.branch);
        let reader = self.reader(&context)?;
        let reader = &reader;
        let branch = &branch;
        let covers = futures::stream::iter(request.folders)
            .map(|folder| async move {
                // A cover is decoration: what could not be read now shows its icon.
                let Ok(index) = self
                    .indexes
                    .at_tip(reader, &folder.repository, branch)
                    .await
                else {
                    return Cover::default();
                };
                let at = folder.path.as_ref().map_or("", FilePath::as_str);
                Cover {
                    files: files(&portraits::cover(reader, &folder.repository, &index, at).await),
                }
            })
            .buffered(READS_AT_ONCE)
            .collect()
            .await;
        Ok(Covers { covers })
    }

    /// What is ready of many files by one request, from the Thumb server, which reads them as the
    /// same person and draws nothing here.
    async fn thumbnails(
        &self,
        request: ThumbnailsRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<FileThumbnails, ToolError> {
        if request.files.len() > MOST_AT_ONCE {
            return Err(ToolError::Rejected(format!(
                "at most {MOST_AT_ONCE} files at a time"
            )));
        }
        // A stage is the USD server's to draw, one at a time, so asking what is ready of it would
        // only cost the calls to say so.
        let (stages, files): (Vec<_>, Vec<_>) = request
            .files
            .iter()
            .enumerate()
            .partition(|(_, file)| is_stage(file.path.file_name()));
        let mut thumbnails = vec![ReadyThumbnail::default(); request.files.len()];
        for (at, _) in &stages {
            thumbnails[*at].pending = true;
        }
        if files.is_empty() {
            return Ok(FileThumbnails { thumbnails });
        }
        let client = context.client().map_err(|error: McpError| {
            ToolError::Rejected(format!("no calls for the caller: {}", error.message))
        })?;
        let sources = files
            .iter()
            .map(|(_, file)| {
                Ok(thumb::FileSource::Lore {
                    repository: thumb::RepositoryId::parse(file.repository.as_str())?,
                    branch: thumb::BranchName::parse(file.branch.as_str())?,
                    path: thumb::FilePath::parse(file.path.as_str())?,
                })
            })
            .collect::<Result<Vec<_>, thumb::ThumbIdError>>()
            .map_err(|error| ToolError::Rejected(error.to_string()))?;
        let ready = client
            .call(thumb::ReadyThumbnailsRequest {
                sources,
                size: thumb_size(request.size),
            })
            .await
            .map_err(|error| ToolError::Rejected(format!("reading the files: {error}")))?;
        for ((at, _), one) in files.iter().zip(ready.thumbnails) {
            thumbnails[*at] = ReadyThumbnail {
                media_type: one.media_type,
                data: one.data,
                pending: one.pending,
            };
        }
        Ok(FileThumbnails { thumbnails })
    }

    /// A file's picture, from the Thumb server, which reads the file as the same person. No Thumb
    /// server leaves no picture; a refusal of the file stays a refusal.
    async fn thumbnail(
        &self,
        request: ThumbnailRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<FileThumbnail, ToolError> {
        let client = context.client().map_err(|error: McpError| {
            ToolError::Rejected(format!("no calls for the caller: {}", error.message))
        })?;
        let parse = |what: &str, error: &dyn std::fmt::Display| {
            ToolError::Rejected(format!("{what}: {error}"))
        };
        let asked = thumb::ThumbnailRequest {
            source: thumb::FileSource::Lore {
                repository: thumb::RepositoryId::parse(request.repository.as_str())
                    .map_err(|error| parse("the repository", &error))?,
                branch: thumb::BranchName::parse(request.branch.as_str())
                    .map_err(|error| parse("the branch", &error))?,
                path: thumb::FilePath::parse(request.path.as_str())
                    .map_err(|error| parse("the path", &error))?,
            },
            size: thumb_size(request.size),
        };
        let drawn = client
            .call(asked)
            .await
            .map_err(|error| ToolError::Rejected(format!("reading the file: {error}")))?;
        Ok(FileThumbnail {
            media_type: drawn.media_type,
            data: drawn.data,
        })
    }
}

impl RepoMcp {
    /// What people pushed to the repositories the caller can read, newest first.
    async fn activity(
        &self,
        request: ActivityRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<Activity, ToolError> {
        let reader = self.reader(&context)?;
        let limit = request.limit.unwrap_or(PUSHES).clamp(1, MOST_PUSHES) as usize;
        let offset = match request.cursor.as_deref() {
            None => 0,
            Some(cursor) => cursor
                .parse::<usize>()
                .map_err(|_| ToolError::Rejected("not a page of this list".to_owned()))?,
        };
        let mut repositories = reader
            .repositories()
            .await
            .map_err(|error| refused("listing your repositories", &error))?;
        if let Some(asked) = &request.repository {
            repositories.retain(|repository| &repository.id == asked);
            if repositories.is_empty() {
                return Err(ToolError::Rejected(
                    "you hold no grant on this repository".to_owned(),
                ));
            }
        }
        let (factory, listed) = tokio::join!(
            reader.factory(),
            futures::stream::iter(repositories)
                .map(|repository| {
                    let reader = reader.clone();
                    async move {
                        let branches = reader.branches(&repository.id).await;
                        (repository, branches)
                    }
                })
                .buffer_unordered(PUSH_READS_AT_ONCE)
                .collect::<Vec<_>>(),
        );
        let factory = factory
            .inspect_err(|error| tracing::warn!(%error, "the factory could not be read"))
            .ok();
        let mut places = Vec::new();
        let mut all_of_the_repository = Vec::new();
        for (repository, branches) in listed {
            let branches = match branches {
                Ok(branches) => branches,
                // One repository Lore does not answer for leaves the others to be seen, but one
                // that was asked for says so.
                Err(error) if request.repository.is_some() => {
                    return Err(refused("reading the repository's branches", &error));
                }
                Err(error) => {
                    tracing::warn!(%error, "a repository's branches could not be read");
                    continue;
                }
            };
            for branch in branches {
                let place = Place {
                    repository: repository.id.clone(),
                    name: repository.name.clone(),
                    branch,
                };
                if request.repository.is_some() {
                    all_of_the_repository.push(place.clone());
                }
                if request
                    .branch
                    .as_ref()
                    .is_none_or(|asked| asked.as_str() == place.branch.name)
                {
                    places.push(place);
                }
            }
        }
        let shown = self
            .activities
            .newest(&reader, places, offset + limit + 1)
            .await;
        let end = offset + limit;
        let pushes = shown
            .iter()
            .skip(offset)
            .take(limit)
            .filter_map(|(place, record)| push_of(place, record, factory.as_ref()))
            .collect();
        let branches = match &request.repository {
            None => Vec::new(),
            Some(repository) => {
                let mut latest = std::collections::HashMap::new();
                let tips = futures::stream::iter(all_of_the_repository.iter().cloned())
                    .map(|place| {
                        let reader = reader.clone();
                        let activities = self.activities.clone();
                        async move {
                            let shown = activities.newest(&reader, vec![place], 1).await;
                            shown.into_iter().next()
                        }
                    })
                    .buffer_unordered(PUSH_READS_AT_ONCE)
                    .collect::<Vec<_>>()
                    .await;
                for (place, record) in tips.into_iter().flatten() {
                    if let Some(push) = push_of(&place, &record, factory.as_ref()) {
                        latest.insert(place.branch.name.clone(), push);
                    }
                }
                let listed = all_of_the_repository
                    .iter()
                    .map(|place| place.branch.clone())
                    .collect::<Vec<_>>();
                branch_rows(repository, &listed, &latest, factory.as_ref())
            }
        };
        Ok(Activity {
            pushes,
            next: (shown.len() > end).then(|| end.to_string()),
            branches,
        })
    }

    /// What a revision changed, as the caller reads it.
    async fn changes(
        &self,
        request: ChangesRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<Changes, ToolError> {
        let reader = self.reader(&context)?;
        match reader
            .changes(
                &request.repository,
                &request.revision,
                request.against.as_ref(),
            )
            .await
        {
            Ok(list) => Ok(Changes {
                against: list.against,
                changes: list.changes,
                truncated: list.truncated,
                too_large: false,
            }),
            Err(HubError::Answered { status, .. })
                if status == reqwest::StatusCode::PAYLOAD_TOO_LARGE =>
            {
                Ok(Changes {
                    too_large: true,
                    ..Changes::default()
                })
            }
            Err(error) => Err(refused("reading what changed", &error)),
        }
    }

    /// How much each push changed, for the rows of a list.
    async fn summaries(
        &self,
        request: SummariesRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<Summaries, ToolError> {
        if request.pushes.len() > MOST_SUMMARIES {
            return Err(ToolError::Rejected(format!(
                "at most {MOST_SUMMARIES} pushes at a time"
            )));
        }
        let reader = self.reader(&context)?;
        let readable = reader
            .repositories()
            .await
            .map_err(|error| refused("listing your repositories", &error))?
            .into_iter()
            .map(|repository| repository.id)
            .collect::<HashSet<_>>();
        let summaries = futures::stream::iter(request.pushes)
            .map(|push| {
                let reader = reader.clone();
                let activities = self.activities.clone();
                let readable = readable.contains(&push.repository);
                async move {
                    if !readable {
                        return Summary {
                            unknown: true,
                            ..Summary::default()
                        };
                    }
                    if let Some(known) = activities.summary(&push.repository, &push.revision) {
                        return known;
                    }
                    match reader.changes(&push.repository, &push.revision, None).await {
                        Ok(list) => {
                            let summary = summary_of(&list.changes, list.truncated);
                            activities.keep_summary(&push.repository, &push.revision, &summary);
                            summary
                        }
                        Err(error) => {
                            tracing::warn!(%error, "what a push changed could not be read");
                            Summary {
                                unknown: true,
                                ..Summary::default()
                            }
                        }
                    }
                }
            })
            .buffered(PUSH_READS_AT_ONCE)
            .collect()
            .await;
        Ok(Summaries { summaries })
    }

    /// The pushes a link's move brought in.
    async fn link_pushes(
        &self,
        request: LinkPushesRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<LinkPushes, ToolError> {
        let reader = self.reader(&context)?;
        let repository = reader
            .repositories()
            .await
            .map_err(|error| refused("listing your repositories", &error))?
            .into_iter()
            .find(|repository| repository.id == request.repository)
            .ok_or_else(|| {
                ToolError::Rejected("you hold no grant on this repository".to_owned())
            })?;
        let branches = reader
            .branches(&repository.id)
            .await
            .map_err(|error| refused("reading the repository's branches", &error))?;
        let (records, truncated) = self
            .activities
            .between(
                &reader,
                &repository.id,
                &request.to,
                request.from.as_ref(),
                MOST_LINK_PUSHES,
            )
            .await
            .map_err(|error| refused("reading the linked repository", &error))?;
        let pushes = records
            .iter()
            .filter_map(|record| {
                let branch = branches
                    .iter()
                    .find(|branch| record.branch_id.as_deref() == Some(branch.id.as_str()))?
                    .clone();
                let place = Place {
                    repository: repository.id.clone(),
                    name: repository.name.clone(),
                    branch,
                };
                push_of(&place, record, None)
            })
            .collect();
        Ok(LinkPushes { pushes, truncated })
    }

    /// A text file's change as a unified diff, since Lore's `ContentDiff` is not implemented.
    async fn file_diff(
        &self,
        request: FileDiffRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<FileDiff, ToolError> {
        let reader = self.reader(&context)?;
        let before_path = request.from_path.as_ref().unwrap_or(&request.path);
        let read = |revision, path| {
            let reader = &reader;
            let repository = &request.repository;
            async move {
                match revision {
                    None => Ok(FileAt::Absent),
                    Some(revision) => {
                        reader
                            .file_at(repository, revision, path, MOST_DIFF_FILE)
                            .await
                    }
                }
            }
        };
        let (before, after) = tokio::try_join!(
            read(request.from.as_ref(), before_path),
            read(request.to.as_ref(), &request.path),
        )
        .map_err(|error| refused("reading the file", &error))?;
        tokio::task::spawn_blocking(move || diff_of(&before, &after))
            .await
            .map_err(|error| ToolError::Rejected(format!("comparing the file: {error}")))
    }
}

/// How much `changes` says a push changed.
fn summary_of(changes: &[crate::contract::Change], truncated: bool) -> Summary {
    let mut pictures = changes
        .iter()
        .filter(|change| change.kind == ChangeKind::File && change.action != ChangeAction::Removed)
        .filter_map(|change| {
            let path = FilePath::parse(change.path.as_str()).ok()?;
            Some((picture_rank(path.file_name())?, path))
        })
        .collect::<Vec<_>>();
    pictures.sort_by_key(|(rank, _)| *rank);
    let count = |kind| {
        changes
            .iter()
            .filter(|change| change.kind == kind)
            .count()
            .try_into()
            .unwrap_or(u32::MAX)
    };
    Summary {
        files: count(ChangeKind::File),
        links: count(ChangeKind::Link),
        pictures: pictures
            .into_iter()
            .take(SUMMARY_PICTURES)
            .map(|(_, path)| path)
            .collect(),
        more: truncated,
        unknown: false,
    }
}

/// Whether what is read could be shown as text.
fn text_of(bytes: &[u8]) -> Option<&str> {
    if bytes[..bytes.len().min(TEXT_SNIFF)].contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

/// A file's two sides as a unified diff, or why there is none.
fn diff_of(before: &FileAt, after: &FileAt) -> FileDiff {
    let bytes = |side: &'_ FileAt| match side {
        FileAt::Absent => Some(Vec::new()),
        FileAt::Bytes(bytes) => Some(bytes.clone()),
        FileAt::TooLarge => None,
    };
    let (Some(old), Some(new)) = (bytes(before), bytes(after)) else {
        return FileDiff {
            too_large: true,
            ..FileDiff::default()
        };
    };
    let (Some(old), Some(new)) = (text_of(&old), text_of(&new)) else {
        return FileDiff {
            binary: true,
            ..FileDiff::default()
        };
    };
    let patch = diffy::create_patch(old, new);
    let (mut added, mut removed) = (0, 0);
    for hunk in patch.hunks() {
        for line in hunk.lines() {
            match line {
                diffy::Line::Insert(_) => added += 1,
                diffy::Line::Delete(_) => removed += 1,
                diffy::Line::Context(_) => {}
            }
        }
    }
    let text = patch.to_string();
    if text.len() > MOST_DIFF {
        return FileDiff {
            added,
            removed,
            too_large: true,
            ..FileDiff::default()
        };
    }
    FileDiff {
        patch: Some(text),
        added,
        removed,
        ..FileDiff::default()
    }
}

fn branch_or_default(branch: Option<BranchName>) -> BranchName {
    branch.unwrap_or_else(|| BranchName::parse(DEFAULT_BRANCH).expect("the default branch's name"))
}

fn files(paths: &[String]) -> Vec<FilePath> {
    paths
        .iter()
        .filter_map(|path| FilePath::parse(path.as_str()).ok())
        .collect()
}

fn browse_item(item: &Item) -> BrowseItem {
    BrowseItem {
        name: item.name.clone(),
        repository: None,
        path: FilePath::parse(item.path.as_str()).ok(),
        entry_type: match item.kind {
            EntryKind::File => EntryType::File,
            EntryKind::Directory => EntryType::Directory,
            EntryKind::Link => EntryType::Link,
        },
        size: item.size,
        stage: item
            .stage
            .as_deref()
            .and_then(|stage| FilePath::parse(stage).ok()),
        cover: (item.kind == EntryKind::Directory).then(|| files(&item.cover)),
    }
}

fn kept_of(media_type: Option<String>, data: Option<String>) -> Kept {
    match (media_type, data) {
        (Some(media_type), Some(data)) => Kept::Picture { media_type, data },
        _ => Kept::Nothing,
    }
}

fn thumb_size(size: ThumbnailSize) -> thumb::ThumbnailSize {
    match size {
        ThumbnailSize::Small => thumb::ThumbnailSize::Small,
        ThumbnailSize::Large => thumb::ThumbnailSize::Large,
    }
}

fn refused(what: &str, error: &HubError) -> ToolError {
    ToolError::Rejected(format!("{what}: {error}"))
}

fn policy() -> RoutePolicy {
    RoutePolicy::permission(RepoPermission::FilesRead).expect("the server's permission")
}

fn app() -> AppUri {
    AppUri::parse(APP_URI).expect("the App's address")
}

static ROUTES: LazyLock<Routes<RepoMcp>> = LazyLock::new(|| {
    Routes::<RepoMcp>::builder(policy())
        .uses(thumb::ThumbPermission::ThumbnailsRead.name())
        .calls_hub()
        .tool::<ListFilesRequest, _, _>(
            "List the Lore repositories you can read or, given a `repository`, what a folder of it holds on a branch: `main` and its top by default.",
            policy(),
            |domain, request, context| async move { domain.list_files(request, context).await },
        )
        .tool::<ThumbnailRequest, _, _>(
            "A picture of a file in a Lore repository you can read, in base64, or none.",
            policy(),
            |domain, request, context| async move { domain.thumbnail(request, context).await },
        )
        .tool::<BrowseRequest, _, _>(
            "One page of the repositories you can read or of what a repository holds, or of what is named by `search` at any depth, with the pictures of what is on it that are ready. A folder with exactly one stage in it names that stage.",
            policy(),
            |domain, request, context| async move { domain.browse(request, context).await },
        )
        .tool::<CoversRequest, _, _>(
            "What shows each of many folders on its card: at most four files, or none.",
            policy(),
            |domain, request, context| async move { domain.covers(request, context).await },
        )
        .tool::<ThumbnailsRequest, _, _>(
            "What is ready of many files by one request: each one's picture as base64, or none, or `pending` when `thumbnail` can still make one.",
            policy(),
            |domain, request, context| async move { domain.thumbnails(request, context).await },
        )
        .tool::<ActivityRequest, _, _>(
            "What people, and the agents working for them, pushed to the Lore repositories you can read, newest first: who, when, what they said and whether the factory serves it. Narrow it with a `repository` and a `branch`.",
            policy(),
            |domain, request, context| async move { domain.activity(request, context).await },
        )
        .tool::<ChangesRequest, _, _>(
            "What one revision changed: each file and link, compared with the revision before it or with `against`.",
            policy(),
            |domain, request, context| async move { domain.changes(request, context).await },
        )
        .tool::<FileDiffRequest, _, _>(
            "A text file's change between two revisions, as a unified diff, or that it is binary or too large to compare.",
            policy(),
            |domain, request, context| async move { domain.file_diff(request, context).await },
        )
        .tool::<SummariesRequest, _, _>(
            "How much each of many pushes changed, and which of its files have a picture.",
            policy(),
            |domain, request, context| async move { domain.summaries(request, context).await },
        )
        .tool::<LinkPushesRequest, _, _>(
            "The pushes a link's move brought in from its repository, newest first.",
            policy(),
            |domain, request, context| async move { domain.link_pushes(request, context).await },
        )
        .app(
            AppBuilder::new(app(), APP_NAME)
                .title(APP_TITLE)
                .description("See what people and their agents did in the Lore repositories you can read, and what those repositories hold, with a picture of each file.")
                .policy(policy())
                .reader(|domain: RepoMcp, _| async move { Ok(domain.app.clone()) }),
        )
        .app_tools(&app(), &[
                ListFilesRequest::TOOL,
                ActivityRequest::TOOL,
                ChangesRequest::TOOL,
                FileDiffRequest::TOOL,
            ], &[UiVisibility::Model, UiVisibility::App])
        .app_tools(
            &app(),
            &[
                BrowseRequest::TOOL,
                ThumbnailRequest::TOOL,
                CoversRequest::TOOL,
                ThumbnailsRequest::TOOL,
                SummariesRequest::TOOL,
                LinkPushesRequest::TOOL,
            ],
            &[UiVisibility::App],
        )
        .build()
});

impl DomainServer for RepoMcp {
    type Contract = RepoContract;
    fn setup() -> &'static McpServerSetup<RepoContract> {
        &SERVER_SETUP
    }
    fn routes() -> &'static Routes<Self> {
        &ROUTES
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_setup_and_documents_admit() {
        std::sync::LazyLock::force(&super::SERVER_SETUP);
        assert!(super::setup::SERVER_DOCS.agent_manual().is_some());
    }

    #[test]
    fn a_file_is_compared_as_text_when_it_is_text() {
        use super::{FileAt, diff_of};
        let bytes = |text: &str| FileAt::Bytes(text.as_bytes().to_vec());
        let changed = diff_of(&bytes("one\ntwo\n"), &bytes("one\nthree\nfour\n"));
        assert_eq!((changed.added, changed.removed), (2, 1));
        assert!(changed.patch.unwrap().contains("@@"));
        let added = diff_of(&FileAt::Absent, &bytes("new\n"));
        assert_eq!((added.added, added.removed), (1, 0));
        let removed = diff_of(&bytes("old\n"), &FileAt::Absent);
        assert_eq!((removed.added, removed.removed), (0, 1));
        assert!(diff_of(&FileAt::Bytes(vec![0, 1, 2]), &bytes("text")).binary);
        assert!(diff_of(&FileAt::Bytes(vec![0xff, 0xfe]), &bytes("text")).binary);
        assert!(diff_of(&FileAt::TooLarge, &bytes("text")).too_large);
    }

    #[test]
    fn a_summary_counts_files_and_links_and_names_pictures_stages_first() {
        use super::{ChangeAction, ChangeKind, summary_of};
        use crate::contract::Change;
        let change = |path: &str, action, kind| Change {
            path: path.to_owned(),
            from_path: None,
            action,
            kind,
            address_from: None,
            address_to: None,
            link: None,
        };
        let summary = summary_of(
            &[
                change("a.png", ChangeAction::Changed, ChangeKind::File),
                change("notes.md", ChangeAction::Changed, ChangeKind::File),
                change("gone.png", ChangeAction::Removed, ChangeKind::File),
                change("b/stage.usda", ChangeAction::Added, ChangeKind::File),
                change("team", ChangeAction::Changed, ChangeKind::Link),
            ],
            false,
        );
        assert_eq!((summary.files, summary.links), (4, 1));
        let pictures = summary
            .pictures
            .iter()
            .map(|path| path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(pictures, ["b/stage.usda", "a.png"]);
    }

    #[test]
    fn the_routes_call_the_hub_and_the_app_document_builds() {
        assert!(super::ROUTES.authorization().calls_hub);
        super::app_document().unwrap();
    }
}
