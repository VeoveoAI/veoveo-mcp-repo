//! Vocabulary and immutable repository revision summaries.
use super::{RepositoryId, Revision};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use veoveo_hub_sdk::ontology::VocabularyIri;

pub fn repository_type() -> VocabularyIri {
    VocabularyIri::new("https://veoveo.ai/vocab/Repository").expect("Repository IRI")
}
pub fn repository_types() -> Vec<VocabularyIri> {
    vec![
        VocabularyIri::new("http://www.w3.org/ns/prov#Entity").expect("PROV Entity"),
        repository_type(),
    ]
}
pub fn revision_type() -> VocabularyIri {
    VocabularyIri::new("https://veoveo.ai/vocab/RepositoryRevision")
        .expect("RepositoryRevision IRI")
}
pub fn revision_types() -> Vec<VocabularyIri> {
    vec![
        VocabularyIri::new("http://www.w3.org/ns/prov#Entity").expect("PROV Entity"),
        revision_type(),
    ]
}
pub fn revision_predicate() -> VocabularyIri {
    VocabularyIri::new("http://purl.org/dc/terms/hasVersion").expect("Dublin Core hasVersion")
}

#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, veoveo_hub_sdk::SingleOutput,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RepositoryRevisionSummary {
    pub repository: RepositoryId,
    pub revision: Revision,
    pub number: u64,
    pub message: String,
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Revision>,
}
