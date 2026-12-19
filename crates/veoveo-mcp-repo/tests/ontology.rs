//! Caller-bound Lore views through the SDK mesh. The Lore and Embedding
//! responses are synthetic fixtures, independent of any deployed repository.
#[path = "support/embedding.rs"]
mod embedding;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::get,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use veoveo_hub_sdk::hosting::{
    Hosted,
    testing::{self, RunningMesh, TestMesh},
};
use veoveo_mcp_repo::{
    hub::Hub,
    mcp::{AUTHORIZATION, RepoMcp},
};
use veoveo_types::PermissionName;

#[derive(Default)]
struct Lore {
    revoked: bool,
    bad_revision: bool,
    bad_branch_repository: bool,
    bad_history_repository: bool,
    bad_history_branch: bool,
    missing_history_echo: bool,
    excessive: bool,
    reads: Vec<(String, String, String)>,
}
type Shared = Arc<Mutex<Lore>>;
fn version() -> String {
    "a".repeat(64)
}
async fn repositories(State(state): State<Shared>) -> Json<Value> {
    let state = state.lock().unwrap();
    Json(
        json!({"repositories":if state.revoked{vec![json!({"id":"empty","name":"Empty"})]}else{
            vec![json!({"id":"repo-one","name":"Readable project"}), json!({"id":"empty","name":"Empty"})]
        }}),
    )
}
async fn branches(
    State(state): State<Shared>,
    Path(repository): Path<String>,
) -> (StatusCode, Json<Value>) {
    let state = state.lock().unwrap();
    if repository == "empty" {
        return (
            StatusCode::OK,
            Json(json!({"repository":repository,"branches":[]})),
        );
    }
    if repository != "repo-one" || state.revoked {
        return (StatusCode::NOT_FOUND, Json(json!({})));
    }
    let rows = if state.excessive {
        (0..65).map(|n|json!({"id":n.to_string(),"name":format!("test-{n}"),"latest":format!("{n:064x}")})).collect::<Vec<_>>()
    } else {
        vec![
            json!({"id":"branch1","name":"feature/ontology","latest":version()}),
            json!({"id":"branch2","name":"feature/second","latest":version()}),
            json!({"id":"branch3","name":"main"}),
        ]
    };
    let echoed = if state.bad_branch_repository {
        "other".to_owned()
    } else {
        repository
    };
    (
        StatusCode::OK,
        Json(json!({"repository":echoed,"branches":rows})),
    )
}
async fn history(
    State(state): State<Shared>,
    Path((repository, branch)): Path<(String, String)>,
    Query(query): Query<BTreeMap<String, String>>,
) -> (StatusCode, Json<Value>) {
    let mut state = state.lock().unwrap();
    let from = query.get("from").cloned().unwrap_or_default();
    if repository != "repo-one"
        || state.revoked
        || from != version()
        || query.get("count").map(String::as_str) != Some("1")
    {
        return (StatusCode::NOT_FOUND, Json(json!({})));
    }
    state.reads.push((repository.clone(), branch.clone(), from));
    let revision = if state.bad_revision {
        "b".repeat(64)
    } else {
        version()
    };
    let mut reply = json!({"revisions":[{"revision":revision,"number":4,"message":"Exact revision","at":42,"by":{"name":"writer"}}]});
    if !state.missing_history_echo {
        reply["repository"] = json!(if state.bad_history_repository {
            "other".to_owned()
        } else {
            repository
        });
        reply["branch"] = json!(if state.bad_history_branch {
            "wrong".to_owned()
        } else {
            branch
        });
    }
    (StatusCode::OK, Json(reply))
}
async fn rpc_read(mesh: &RunningMesh, uri: &str) -> Value {
    mesh.request("repo", "resources/read", json!({"uri":uri}))
        .await
}
fn read_json(answer: &Value, uri: &str, ontology: bool) -> Value {
    let result = &answer["result"];
    assert_eq!(result["contents"][0]["uri"], uri, "{answer}");
    assert_eq!(result["ttlMs"], 0);
    assert_eq!(result["cacheScope"], "private");
    if ontology {
        assert_eq!(result["_meta"]["ai.veoveo/ontology"], json!({"revision":1}));
        assert_eq!(result["contents"][0]["mimeType"], "application/ld+json");
    }
    serde_json::from_str(result["contents"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn exact_versions_and_search_follow_the_fresh_callers_lore_grant() {
    tokio::time::timeout(Duration::from_secs(60),async{
        let _=veoveo_hub_sdk::tls::install();
        let state:Shared=Arc::default();
        let mut mesh=TestMesh::bind().await;
        let texts=embedding::serve(&mut mesh);
        mesh.hub_route(Router::new()
            .route("/lore/repositories",get(repositories))
            .route("/lore/repositories/{repository}/branches",get(branches))
            .route("/lore/repositories/{repository}/history/{branch}",get(history))
            .with_state(state.clone()));
        let calls=mesh.register(AUTHORIZATION.clone());
        let temp=tempfile::tempdir().unwrap();
        let domain=RepoMcp::new(Hub::new(mesh.base(),reqwest::Client::new()).unwrap(),temp.path().to_owned()).unwrap();
        mesh.serve(testing::for_domain::<RepoMcp>().calls(calls).handler(move||Hosted::new(domain.clone())).build());
        let mesh=mesh.granting(["repo.files.read","embedding.embeddings.create"].map(|permission|PermissionName::parse(permission).unwrap())).start();

        let repo="repo://repositories/repo-one";
        let graph=format!("{repo}/description");
        let revision=format!("{repo}/revisions/{}",version());
        assert_eq!(read_json(&rpc_read(&mesh,repo).await,repo,false),json!({"id":"repo-one","name":"Readable project"}));
        let doc=read_json(&rpc_read(&mesh,&graph).await,&graph,true);
        assert_eq!(doc,json!({
            "@id":repo,"@type":["http://www.w3.org/ns/prov#Entity","https://veoveo.ai/vocab/Repository"],
            "http://purl.org/dc/terms/hasVersion":[{"@id":revision,"@type":["http://www.w3.org/ns/prov#Entity","https://veoveo.ai/vocab/RepositoryRevision"]}]
        }));
        assert_eq!(state.lock().unwrap().reads,vec![("repo-one".into(),"feature/ontology".into(),version())]);
        let summary=read_json(&rpc_read(&mesh,&revision).await,&revision,false);
        assert_eq!(summary,json!({"repository":"repo-one","revision":version(),"number":4,"message":"Exact revision","at":42}));
        let empty="repo://repositories/empty/description";
        assert_eq!(read_json(&rpc_read(&mesh,empty).await,empty,true),json!({"@id":"repo://repositories/empty","@type":["http://www.w3.org/ns/prov#Entity","https://veoveo.ai/vocab/Repository"]}));

        let disjoint=mesh.call("repo","search_knowledge",json!({"parts":[{"type":"text","text":"project"}],"types":["https://schema.org/Person"]})).await;
        assert_eq!(disjoint["result"]["structuredContent"]["hits"],json!([]));
        assert!(texts.lock().unwrap().is_empty());
        let found=mesh.call("repo","search_knowledge",json!({"parts":[{"type":"text","text":"project"}],"types":["https://veoveo.ai/vocab/Repository"],"limit":1})).await;
        assert_eq!(found["result"]["structuredContent"]["hits"][0]["uri"],repo,"{found}");
        assert_eq!(found["result"]["structuredContent"]["hits"][0]["types"],json!(["http://www.w3.org/ns/prov#Entity","https://veoveo.ai/vocab/Repository"]));
        assert_eq!(&*texts.lock().unwrap(),&["project","Empty","Readable project"]);

        state.lock().unwrap().bad_branch_repository=true;
        let read_count=state.lock().unwrap().reads.len();
        assert!(rpc_read(&mesh,&graph).await["error"].is_object());
        assert_eq!(state.lock().unwrap().reads.len(),read_count);
        state.lock().unwrap().bad_branch_repository=false;
        state.lock().unwrap().bad_history_repository=true;
        assert!(rpc_read(&mesh,&revision).await["error"].is_object());
        assert!(rpc_read(&mesh,&graph).await["error"].is_object());
        state.lock().unwrap().bad_history_repository=false;
        state.lock().unwrap().bad_history_branch=true;
        assert!(rpc_read(&mesh,&revision).await["error"].is_object());
        state.lock().unwrap().bad_history_branch=false;
        state.lock().unwrap().missing_history_echo=true;
        assert!(rpc_read(&mesh,&revision).await["error"].is_object());
        state.lock().unwrap().missing_history_echo=false;
        state.lock().unwrap().bad_revision=true;
        assert!(rpc_read(&mesh,&revision).await["error"].is_object());
        assert!(rpc_read(&mesh,&graph).await["error"].is_object());
        state.lock().unwrap().bad_revision=false;
        state.lock().unwrap().excessive=true;
        let too_many=rpc_read(&mesh,&graph).await;
        assert!(too_many["error"]["message"].as_str().unwrap().contains("too many distinct branch tips"));
        state.lock().unwrap().excessive=false;
        state.lock().unwrap().revoked=true;
        let read_count=state.lock().unwrap().reads.len();
        for uri in [repo,graph.as_str(),revision.as_str()]{
            assert!(rpc_read(&mesh,uri).await["error"].is_object());
        }
        assert_eq!(state.lock().unwrap().reads.len(),read_count,"revoked targets never reach history");
        let again=mesh.call("repo","search_knowledge",json!({"parts":[{"type":"text","text":"project"}],"limit":2})).await;
        let hits=again["result"]["structuredContent"]["hits"].as_array().unwrap_or_else(||panic!("{again}"));
        assert_eq!(hits.len(),1);
        assert_eq!(hits[0]["uri"],"repo://repositories/empty");
    }).await.expect("ontology test deadline");
}
