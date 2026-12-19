//! Fresh caller-bound Lore identities and no retained knowledge index.
use super::{RepoMcp, policy};
use crate::{
    contract::{
        ReadRepository, ReadRepositoryDescription, ReadRepositoryRevision, RepoResource,
        RepositoryId, RepositoryRevisionSummary, RepositorySummary, Revision, repository_type,
        repository_types, revision_predicate, revision_type, revision_types,
    },
    hub::{HubError, Reader},
};
use futures::{StreamExt, TryStreamExt, stream};
use rmcp::{ErrorData as McpError, RoleServer, service::RequestContext};
use std::{collections::BTreeMap, time::Duration};
use veoveo_hub_sdk::{
    hosting::{ClientContext, ReadCache, ResourceBuilder, RoutesBuilder, ToolError},
    knowledge::{
        KnowledgeCollection, KnowledgeHit, KnowledgeQuery, KnowledgeSearch, KnowledgeTypes,
        SearchContext, SnapshotDocument, Snippet, rank_snapshot,
    },
    ontology::{OntologyDescription, RelatedNode, ShapePath, ShapeProperty, ontology_shape},
};
use veoveo_mcp_embedding::client::EmbeddingClient;
use veoveo_types::{ResourceAddress as _, ResourceUri};

const MAX_TIPS: usize = 64;
const TIP_READS: usize = 8;
const TIP_TIMEOUT: Duration = Duration::from_secs(30);
/// The native history route requires this label even when `from` specifies
/// the exact revision. Lore resolves that signature independently of the
/// label, as the branch-history reader already does for linked pushes.
const EXACT_HISTORY_LABEL: &str = "main";

fn collection() -> KnowledgeCollection {
    KnowledgeCollection::parse("repo.repositories").expect("repository collection")
}
fn types() -> KnowledgeTypes {
    KnowledgeTypes::new(repository_types()).expect("repository classes")
}

pub(super) async fn repository_summaries(
    reader: &Reader,
) -> Result<Vec<RepositorySummary>, HubError> {
    let mut repositories = reader.repositories().await?;
    repositories.sort_by_key(|repository| repository.name.to_lowercase());
    Ok(repositories
        .into_iter()
        .map(|repository| RepositorySummary {
            id: repository.id,
            name: repository.name,
        })
        .collect())
}

fn unavailable() -> McpError {
    McpError::invalid_params("repository or revision is unavailable", None)
}
fn read_failed() -> McpError {
    McpError::internal_error("repository observation failed", None)
}
fn address(resource: RepoResource) -> Result<ResourceUri, McpError> {
    resource.to_uri().map_err(|_| read_failed())
}
async fn repository(reader: &Reader, id: &RepositoryId) -> Result<RepositorySummary, McpError> {
    let listings = repository_summaries(reader)
        .await
        .map_err(|_| read_failed())?;
    let mut matching = listings.into_iter().filter(|summary| summary.id == *id);
    let found = matching.next().ok_or_else(unavailable)?;
    if matching.next().is_some() {
        return Err(read_failed());
    }
    Ok(found)
}

async fn exact_revision(
    reader: &Reader,
    repository: &RepositoryId,
    branch: &str,
    revision: &Revision,
) -> Result<Option<RepositoryRevisionSummary>, McpError> {
    let history = match reader.history(repository, branch, Some(revision), 1).await {
        Ok(history) => history,
        Err(HubError::Answered {
            status:
                reqwest::StatusCode::NOT_FOUND
                | reqwest::StatusCode::FORBIDDEN
                | reqwest::StatusCode::UNAUTHORIZED,
            ..
        }) => {
            return Ok(None);
        }
        Err(_) => return Err(read_failed()),
    };
    if history.revisions.is_empty() {
        return Ok(None);
    }
    if history.revisions.len() != 1 {
        return Err(read_failed());
    }
    let record = history.revisions.into_iter().next().expect("one revision");
    if record.revision != *revision {
        return Err(read_failed());
    }
    Ok(Some(RepositoryRevisionSummary {
        repository: repository.clone(),
        revision: record.revision,
        number: record.number,
        message: record.message,
        at: record.at,
        parent: record.parent,
    }))
}

async fn read_repository(
    domain: RepoMcp,
    read: ReadRepository,
    ctx: RequestContext<RoleServer>,
) -> Result<RepositorySummary, McpError> {
    repository(&domain.reader(&ctx)?, &read.repository).await
}
async fn read_revision(
    domain: RepoMcp,
    read: ReadRepositoryRevision,
    ctx: RequestContext<RoleServer>,
) -> Result<RepositoryRevisionSummary, McpError> {
    let reader = domain.reader(&ctx)?;
    repository(&reader, &read.repository).await?;
    let summary = exact_revision(
        &reader,
        &read.repository,
        EXACT_HISTORY_LABEL,
        &read.revision,
    )
    .await?
    .ok_or_else(unavailable)?;
    repository(&reader, &read.repository).await?;
    Ok(summary)
}

async fn read_description(
    domain: RepoMcp,
    read: ReadRepositoryDescription,
    ctx: RequestContext<RoleServer>,
) -> Result<OntologyDescription, McpError> {
    let reader = domain.reader(&ctx)?;
    repository(&reader, &read.repository).await?;
    let mut branches = reader
        .branches(&read.repository)
        .await
        .map_err(|_| read_failed())?;
    branches.sort_by(|a, b| a.name.cmp(&b.name));
    let mut tips = BTreeMap::new();
    for branch in branches {
        if let Some(revision) = branch.latest {
            tips.entry(revision).or_insert(branch.name);
            if tips.len() > MAX_TIPS {
                return Err(McpError::invalid_params(
                    "repository has too many distinct branch tips",
                    None,
                ));
            }
        }
    }
    let id = &read.repository;
    let reader_ref = &reader;
    let observations = stream::iter(tips.into_iter().map(|(revision, branch)| async move {
        exact_revision(reader_ref, id, &branch, &revision).await
    }))
    .buffer_unordered(TIP_READS)
    .try_collect::<Vec<_>>();
    let observations = tokio::time::timeout(TIP_TIMEOUT, observations)
        .await
        .map_err(|_| read_failed())??;
    repository(&reader, &read.repository).await?;
    let mut nodes = observations
        .into_iter()
        .flatten()
        .map(|record| {
            Ok(RelatedNode {
                id: address(RepoResource::RepositoryRevision {
                    repository: record.repository,
                    revision: record.revision,
                })?,
                types: revision_types(),
                referenced_by: vec![],
            })
        })
        .collect::<Result<Vec<_>, McpError>>()?;
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    let mut direct = BTreeMap::new();
    if !nodes.is_empty() {
        direct.insert(revision_predicate(), nodes);
    }
    Ok(OntologyDescription {
        id: address(RepoResource::Repository(read.repository))?,
        types: repository_types(),
        direct,
        reverse: Default::default(),
    })
}

pub(super) fn register(routes: RoutesBuilder<RepoMcp>) -> RoutesBuilder<RepoMcp> {
    routes
        .template::<ReadRepository, _, _>(
            ResourceBuilder::new("Repository")
                .knowledge(collection())
                .reader(read_repository)
                .policy(policy())
                .cache(ReadCache::NoStore),
        )
        .ontology_shaped::<ReadRepository, ReadRepositoryDescription, _, _>(
            ontology_shape(
                repository_type(),
                vec![ShapeProperty::new(
                    ShapePath::direct(revision_predicate()),
                    revision_type(),
                )],
            )
            .expect("Repository shape"),
            ResourceBuilder::new("Repository description")
                .reader(read_description)
                .policy(policy())
                .cache(ReadCache::NoStore),
        )
        .template::<ReadRepositoryRevision, _, _>(
            ResourceBuilder::new("Repository revision")
                .reader(read_revision)
                .policy(policy())
                .cache(ReadCache::NoStore),
        )
}

pub(super) struct RepositorySearch;
impl KnowledgeSearch<RepoMcp> for RepositorySearch {
    async fn search(
        &self,
        ctx: SearchContext<RepoMcp>,
        query: KnowledgeQuery,
    ) -> Result<Vec<KnowledgeHit>, ToolError> {
        if !query.searches(&collection()) || !query.types.matches(&types()) {
            return Ok(vec![]);
        }
        let reader = ctx.domain.reader(&ctx.request)?;
        let mut snapshot = repository_summaries(&reader)
            .await
            .map_err(|_| read_failed())?;
        snapshot.sort_by(|a, b| a.id.cmp(&b.id));
        if snapshot.is_empty() {
            return Ok(vec![]);
        }
        let docs = snapshot
            .iter()
            .map(|repo| {
                Ok(SnapshotDocument {
                    hit: KnowledgeHit {
                        uri: address(RepoResource::Repository(repo.id.clone()))?,
                        collection: collection(),
                        types: types(),
                        title: repo.name.clone(),
                        snippet: Snippet::new(repo.name.clone()),
                        modified_at: None,
                    },
                    text: repo.name.clone(),
                })
            })
            .collect::<Result<Vec<_>, McpError>>()?;
        let hits = rank_snapshot(&EmbeddingClient, &ctx.request.client()?, &query, docs)
            .await
            .map_err(|error| ToolError::Rejected(error.to_string()))?;
        let mut current = repository_summaries(&reader)
            .await
            .map_err(|_| read_failed())?;
        current.sort_by(|a, b| a.id.cmp(&b.id));
        if snapshot != current {
            return Err(ToolError::Rejected(
                "repository listing changed during search".into(),
            ));
        }
        Ok(hits)
    }
}
