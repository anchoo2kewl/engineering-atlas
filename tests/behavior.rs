use std::path::Path;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use engineering_atlas::{
    App,
    auth::{avatar, company_email, safe_next},
    model::{Graph, Proposal, analyze},
    router,
    search::Search,
    store::Store,
};
use tower::ServiceExt;

fn graph() -> Graph {
    serde_json::from_str(include_str!("../examples/demo.json")).unwrap()
}

#[test]
fn snapshots_survive_restore_and_activation_without_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("atlas.redb");
    let first = graph();
    let id;
    let second_id;
    {
        let store = Store::open(&path).unwrap();
        id = store.import(&first).unwrap();
        assert_eq!(id, store.import(&first).unwrap());
        let mut second = first.clone();
        second.title = "New product snapshot".into();
        second_id = store.import(&second).unwrap();
        assert_eq!(store.graph("latest").unwrap().title, second.title);
        store.activate(&id).unwrap();
        assert_eq!(store.graph("latest").unwrap().digest().unwrap(), id);
        assert_eq!(store.graph(&second_id).unwrap().title, second.title);
    }
    std::fs::copy(&path, dir.path().join("restored.redb")).unwrap();
    let restored = Store::open(&dir.path().join("restored.redb")).unwrap();
    assert_eq!(restored.graph("latest").unwrap().digest().unwrap(), id);
    assert!(restored.graph(&second_id).is_ok());
}

#[test]
fn impact_follows_typed_paths_and_leaves_baseline_unchanged() {
    let g = graph();
    let before = g.digest().unwrap();
    assert_eq!(
        before,
        engineering_atlas::model::hash(&serde_json::to_vec(&g).unwrap())
    );
    let s = analyze(
        &g,
        Proposal {
            base: before.clone(),
            title: "Change membership".into(),
            requirements: "Preserve workspace isolation".into(),
            targets: vec!["identity".into()],
        },
        "engineer@example.com".into(),
        1,
    )
    .unwrap();
    assert!(s.effects.iter().any(|e| e.node == "gateway"));
    assert!(s.effects.iter().any(|e| e.node == "discovery"));
    assert!(s.effects.iter().any(|e| e.node == "contracts"));
    assert!(!s.effects.iter().any(|e| e.node == "orbit"));
    assert!(s.effects.iter().all(|e| {
        !e.path.is_empty()
            && e.path
                .iter()
                .all(|id| g.edges.iter().any(|edge| &edge.id == id))
    }));
    assert_eq!(g.digest().unwrap(), before);
    assert!(
        analyze(
            &g,
            Proposal {
                base: before,
                title: "Invalid".into(),
                requirements: "".into(),
                targets: vec!["missing".into()]
            },
            "test".into(),
            1
        )
        .is_err()
    );
}

#[test]
fn invalid_graph_cannot_replace_active_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("a.redb")).unwrap();
    let mut g = graph();
    let original = store.import(&g).unwrap();
    g.edges[0].to = "missing".into();
    assert!(store.import(&g).is_err());
    assert_eq!(store.graph("latest").unwrap().digest().unwrap(), original);
    g = graph();
    g.nodes.push(g.nodes[0].clone());
    assert!(store.import(&g).is_err());
}

#[test]
fn search_rebuild_returns_the_same_evidence() {
    let g = graph();
    let id = g.digest().unwrap();
    let a = Search::build(&g, id.clone()).unwrap();
    let b = Search::build(&g, id).unwrap();
    let first = a.read().unwrap().query("membership", 20).unwrap();
    assert!(!first.is_empty());
    assert_eq!(first, b.read().unwrap().query("membership", 20).unwrap());
}

#[test]
fn avatar_and_email_boundaries_refuse_foreign_and_ambiguous_values() {
    let origin = "https://hub.example.com";
    let valid = format!("{origin}/avatars/{}.png", "a".repeat(64));
    assert_eq!(avatar(&valid, origin), valid);
    for value in [
        valid.replace("hub.example.com", "evil.example.com"),
        valid.replace("https:", "http:"),
        format!("{valid}?token=x"),
        format!(
            "https://user@hub.example.com/avatars/{}.png",
            "a".repeat(64)
        ),
        format!("https://hub.example.com:444/avatars/{}.png", "a".repeat(64)),
    ] {
        assert!(avatar(&value, origin).is_empty());
    }
    assert!(company_email("member@example.com", "example.com"));
    for v in [
        "member@example.com.evil",
        "member@evil.com",
        "@example.com",
        "a b@example.com",
    ] {
        assert!(!company_email(v, "example.com"));
    }
}

#[tokio::test]
async fn private_data_is_closed_without_sso_and_demo_is_synthetic() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("a.redb")).unwrap();
    store.import(&graph()).unwrap();
    let app = router(App::new(store, None).unwrap());
    for path in [
        "/api/summary",
        "/api/brief",
        "/api/changes",
        "/api/question?question=access",
        "/api/catalog",
        "/api/openapi.json",
        "/api/mcp",
        "/api/nodes?q=identity",
        "/api/subgraph",
        "/api/source/identity",
        "/api/evidence?q=membership",
        "/api/milestones",
        "/api/export",
        "/api/revisions",
        "/api/scenarios",
    ] {
        let r = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(r.headers()["cache-control"], "no-store");
    }
    let r = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/workspace")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::SEE_OTHER);
    let r = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/demo/graph")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(r.into_body(), 100000).await.unwrap();
    let demo: Graph = serde_json::from_slice(&bytes).unwrap();
    assert!(demo.synthetic);
    for path in [
        "/",
        "/demo",
        "/favicon.ico",
        "/assets/logo.svg",
        "/assets/app.js",
    ] {
        let r = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{path}");
    }
    assert!(Path::new("LICENSE").exists());
}

#[test]
fn sign_in_preserves_only_local_workspace_deep_links() {
    assert_eq!(
        safe_next("/workspace?view=releases"),
        "/workspace?view=releases"
    );
    for target in [
        "https://evil.example/",
        "//evil.example/",
        "/workspace/../auth",
        "/workspace?x=\r\nLocation: evil",
        "/workspace\\evil",
        "/workspace?x=\0",
        "/workspace?x=\t",
    ] {
        assert_eq!(safe_next(target), "/workspace");
    }
}

#[test]
fn online_backup_is_a_consistent_snapshot_and_keeps_private_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("live.redb")).unwrap();
    let original = store.import(&graph()).unwrap();
    store.put("test:private", &"private value").unwrap();
    let backup_path = dir.path().join("backup.redb");
    store.backup(&backup_path).unwrap();
    let restored = Store::open(&backup_path).unwrap();
    assert_eq!(
        restored.graph("latest").unwrap().digest().unwrap(),
        original
    );
    assert_eq!(
        restored.get::<String>("test:private").unwrap().unwrap(),
        "private value"
    );
    store.put("test:private", &"new value").unwrap();
    assert_eq!(
        restored.get::<String>("test:private").unwrap().unwrap(),
        "private value"
    );
}

#[test]
fn human_briefs_hide_code_maps_and_questions_keep_citations_and_project_scope() {
    let mut g = graph();
    let mut other = g.nodes[0].clone();
    other.id = "other-project".into();
    other.kind = "document".into();
    other.label = "Isolated access control".into();
    other.evidence.source = "Other company project".into();
    g.nodes.push(other);
    g.nodes
        .iter_mut()
        .find(|n| n.id == "guide-2")
        .unwrap()
        .properties
        .insert(
            "sources".into(),
            serde_json::json!(["other-project", "identity", "security"]),
        );
    let knowledge = engineering_atlas::knowledge::Knowledge::build(&g);
    let brief = knowledge.brief(&g, "fixed", "Orbit · synthetic example");
    assert!(brief["components"].as_array().unwrap().len() <= 6);
    assert!(brief["curated"].as_bool().unwrap());
    assert!(brief["flow"].as_array().unwrap().len() <= 5);
    let search = Search::build(&g, "fixed".into())
        .unwrap()
        .into_inner()
        .unwrap();
    let result = knowledge
        .question(
            &g,
            &search,
            "fixed",
            "How does access control work?",
            "Orbit · synthetic example",
        )
        .unwrap();
    assert_eq!(result["answer_generated"], false);
    assert!(serde_json::to_vec(&result).unwrap().len() <= 60000);
    assert!(
        result["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n["source"]["source"] == "Orbit · synthetic example")
    );
    assert!(
        result["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "identity" || n["id"] == "security")
    );
    assert!(
        knowledge
            .question(&g, &search, "fixed", "?", "missing")
            .is_err()
    );
    assert!(
        knowledge
            .question(&g, &search, "fixed", &"a".repeat(2001), "")
            .is_err()
    );
}

#[test]
fn human_change_summaries_keep_new_and_unrelated_records_visible() {
    let mut g = graph();
    let mut new = g.nodes.iter().find(|n| n.id == "release3").unwrap().clone();
    new.id = "fresh-release".into();
    new.label = "A new feature".into();
    new.properties
        .insert("date".into(), serde_json::json!("2027-01-01"));
    g.nodes.push(new);
    let mut other = g.nodes.iter().find(|n| n.id == "release2").unwrap().clone();
    other.id = "other-release".into();
    other.evidence.source = "Other project".into();
    g.nodes.push(other);
    let k = engineering_atlas::knowledge::Knowledge::build(&g);
    let r = k.changes(&g, "", 0);
    let rows = r["changes"].as_array().unwrap();
    assert!(rows.iter().any(|n| n["id"] == "fresh-release"));
    assert!(rows.iter().any(|n| n["id"] == "other-release"));
    assert!(rows.iter().any(|n| n["kind"] == "guide"));
}

#[test]
fn english_change_questions_include_the_current_change_summaries() {
    let g = graph();
    let k = engineering_atlas::knowledge::Knowledge::build(&g);
    let search = Search::build(&g, "fixed".into())
        .unwrap()
        .into_inner()
        .unwrap();
    let pack = k
        .question(&g, &search, "fixed", "What changed recently?", "")
        .unwrap();
    assert!(!pack["recent_changes"].as_array().unwrap().is_empty());
    assert!(
        pack["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "guide-5")
    );
}

#[test]
fn company_briefs_do_not_claim_one_projects_flow_and_citations_encode_ids() {
    let mut g = graph();
    let mut node = g.nodes[0].clone();
    node.id = "record&x=#?+%".into();
    node.kind = "document".into();
    node.label = "Citation example".into();
    g.nodes.push(node);
    let k = engineering_atlas::knowledge::Knowledge::build(&g);
    let brief = k.brief(&g, "fixed", "");
    assert!(brief["flow"].as_array().unwrap().is_empty());
    assert!(brief["components"].as_array().unwrap().is_empty());
    let search = Search::build(&g, "fixed".into())
        .unwrap()
        .into_inner()
        .unwrap();
    let pack = k
        .question(&g, &search, "fixed", "Citation example", "")
        .unwrap();
    let item = pack["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "record&x=#?+%")
        .unwrap();
    let url = url::Url::parse(&format!(
        "https://example.com{}",
        item["url"].as_str().unwrap()
    ))
    .unwrap();
    let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(query["record"], "record&x=#?+%");
    assert_eq!(query["revision"], "fixed");
}

#[tokio::test]
async fn public_demo_uses_the_same_query_limits() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("demo.redb")).unwrap();
    let app = router(App::new(store, None).unwrap());
    for route in ["brief", "changes", "question"] {
        let request = Request::builder()
            .uri(format!("/demo/{route}?project={}", "x".repeat(201)))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
}

#[test]
fn change_how_to_questions_keep_the_subject_before_release_history() {
    let g = graph();
    let k = engineering_atlas::knowledge::Knowledge::build(&g);
    let search = Search::build(&g, "fixed".into())
        .unwrap()
        .into_inner()
        .unwrap();
    let pack = k
        .question(&g, &search, "fixed", "How do I change access control?", "")
        .unwrap();
    assert!(pack["recent_changes"].as_array().unwrap().is_empty());
    assert_eq!(pack["evidence"][0]["id"], "guide-2");
}

#[test]
fn human_source_prose_removes_formatting_without_losing_code_types() {
    let mut n = graph()
        .nodes
        .into_iter()
        .find(|n| n.id == "gateway")
        .unwrap();
    n.description=r#"<P class="x">Use <CODE>policy</CODE> and <a title="2 > 1" href="/docs">the guide</a>.</P><p>Keep Vec<String> and a < b and <p-value>.</p><br  /><em>Read more.</em>"#.into();
    assert_eq!(
        engineering_atlas::knowledge::purpose(&n),
        "Use policy and the guide. Keep Vec<String> and a < b and <p-value>. Read more."
    );
}
