//! The server as a provider of typed calls, available without the server runtime.
use veoveo_hub_sdk::calls::ProviderContract;
use veoveo_types::ServerSlug;

pub struct RepoProvider;
impl ProviderContract for RepoProvider {
    fn slug() -> ServerSlug {
        crate::server()
    }
}

use super::{RepoResource, RepositoryId, RepositoryRevisionSummary, RepositorySummary, Revision};
#[derive(Debug, Clone)]
#[veoveo_hub_sdk::resource_read(provider=RepoProvider,address_type=RepoResource,
    content=RepositorySummary,template="repo://repositories/{repository}",address=RepoResource::Repository(self.repository.clone()),
    parse=|address|match address{RepoResource::Repository(repository)=>Some(Self{repository:repository.clone()}),_=>None})]
pub struct ReadRepository {
    pub repository: RepositoryId,
}

#[derive(Debug, Clone)]
#[veoveo_hub_sdk::resource_read(provider=RepoProvider,address_type=RepoResource,
    content=veoveo_hub_sdk::ontology::OntologyDescription,template="repo://repositories/{repository}/description",address=RepoResource::RepositoryDescription(self.repository.clone()),
    parse=|address|match address{RepoResource::RepositoryDescription(repository)=>Some(Self{repository:repository.clone()}),_=>None})]
pub struct ReadRepositoryDescription {
    pub repository: RepositoryId,
}

#[derive(Debug, Clone)]
#[veoveo_hub_sdk::resource_read(provider=RepoProvider,address_type=RepoResource,
    content=RepositoryRevisionSummary,template="repo://repositories/{repository}/revisions/{revision}",address=RepoResource::RepositoryRevision{repository:self.repository.clone(),revision:self.revision.clone()},
    parse=|address|match address{RepoResource::RepositoryRevision{repository,revision}=>Some(Self{repository:repository.clone(),revision:revision.clone()}),_=>None})]
pub struct ReadRepositoryRevision {
    pub repository: RepositoryId,
    pub revision: Revision,
}
