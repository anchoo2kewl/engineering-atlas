use super::*;
use axum::{body::Body, http::Request};
use tower::ServiceExt;

async fn fixture() -> (Shared, tempfile::TempDir, Vec<(String, Session)>) {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(&dir.path().join("atlas.redb")).unwrap();
    let graph: crate::model::Graph =
        serde_json::from_str(include_str!("../examples/demo.json")).unwrap();
    store.import(&graph).unwrap();
    let mut people = Vec::new();
    let mut sessions = Vec::new();
    for i in 0..5 {
        let member = Member {
            uid: format!("uid-{i}"),
            email: format!("member{i}@example.com"),
            name: format!("Member {i}"),
            picture: String::new(),
            admin: i == 0,
        };
        let raw = random();
        let session = Session {
            issuer: "https://sso.example.com/".into(),
            subject: format!("subject-{i}"),
            uid: member.uid.clone(),
            email: member.email.clone(),
            expires: now() + 600,
            csrf: random(),
        };
        store
            .put(&format!("session:{}", hash(raw.as_bytes())), &session)
            .unwrap();
        people.push(member);
        sessions.push((raw, session));
    }
    let auth = Arc::new(Auth {
        origin: "https://engineering.example.com".into(),
        issuer: "https://sso.example.com/".into(),
        client_id: "test".into(),
        secret: String::new(),
        directory: "https://sso.example.com/api".into(),
        directory_token: String::new(),
        domain: "example.com".into(),
        member_group: "members".into(),
        admin_group: "admins".into(),
        avatar_origin: "https://hub.example.com".into(),
        client: reqwest::Client::new(),
        logins: Mutex::new(HashMap::new()),
        roster: Mutex::new(Some((Instant::now(), people))),
    });
    (crate::App::new(store, Some(auth)).unwrap(), dir, sessions)
}

#[tokio::test]
async fn all_five_members_can_read_and_only_current_admin_can_activate() {
    let (state, _dir, sessions) = fixture().await;
    let revision = state.store.get::<String>("latest").unwrap().unwrap();
    for (i, (raw, session)) in sessions.iter().enumerate() {
        let app = crate::router(state.clone());
        let request = Request::builder()
            .uri("/api/summary")
            .header(header::COOKIE, format!("__Host-atlas-session={raw}"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::OK
        );
        let request = Request::builder()
            .method("POST")
            .uri(format!("/api/activate/{revision}"))
            .header(header::COOKIE, format!("__Host-atlas-session={raw}"))
            .header(header::ORIGIN, "https://engineering.example.com")
            .header("x-atlas-csrf", &session.csrf)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.oneshot(request).await.unwrap().status(),
            if i == 0 {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            }
        );
    }
}

#[tokio::test]
async fn revoked_members_stale_roster_and_cross_site_writes_are_refused() {
    let (state, _dir, sessions) = fixture().await;
    let (raw, session) = &sessions[0];
    let app = crate::router(state.clone());
    let request = Request::builder()
        .method("POST")
        .uri("/api/token")
        .header(header::COOKIE, format!("__Host-atlas-session={raw}"))
        .header(header::ORIGIN, "https://evil.example")
        .header("x-atlas-csrf", &session.csrf)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let request = Request::builder()
        .uri("/api/summary")
        .header(header::COOKIE, format!("__Host-atlas-session={raw}"))
        .header("x-atlas-revision", "outdated")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let auth = state.auth.as_ref().unwrap();
    *auth.roster.lock().await = Some((Instant::now(), Vec::new()));
    let request = Request::builder()
        .uri("/api/summary")
        .header(header::COOKIE, format!("__Host-atlas-session={raw}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    *auth.roster.lock().await = Some((Instant::now() - Duration::from_secs(61), Vec::new()));
    assert!(auth.members().await.is_err());
}

#[tokio::test]
async fn historical_evidence_and_edge_only_changes_remain_visible() {
    let (state, _dir, sessions) = fixture().await;
    let original = state.store.get::<String>("latest").unwrap().unwrap();
    let mut graph = state.store.graph(&original).unwrap();
    graph.edges.pop();
    let candidate = state.store.import(&graph).unwrap();
    let app = crate::router(state.clone());
    let raw = &sessions[0].0;
    let request = Request::builder()
        .uri(format!("/api/diff?base={original}&candidate={candidate}"))
        .header(header::COOKIE, format!("__Host-atlas-session={raw}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 100000)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["counts"]["edges_removed"], 1);
    let request = Request::builder()
        .uri(format!("/api/node/identity?revision={original}"))
        .header(header::COOKIE, format!("__Host-atlas-session={raw}"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 100000)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["revision"], original);
}
#[tokio::test]
async fn personal_tokens_are_read_only_and_can_be_revoked() {
    let (state, _dir, sessions) = fixture().await;
    let (raw, session) = &sessions[0];
    let app = crate::router(state.clone());
    let request = Request::builder()
        .method("POST")
        .uri("/api/token")
        .header(header::COOKIE, format!("__Host-atlas-session={raw}"))
        .header(header::ORIGIN, "https://engineering.example.com")
        .header("x-atlas-csrf", &session.csrf)
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 10000)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let token = value["token"].as_str().unwrap();
    let request = Request::builder()
        .uri("/api/summary")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::OK
    );
    let request = Request::builder()
        .method("POST")
        .uri("/api/token")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/tokens/{}/revoke", hash(token.as_bytes())))
        .header(header::COOKIE, format!("__Host-atlas-session={raw}"))
        .header(header::ORIGIN, "https://engineering.example.com")
        .header("x-atlas-csrf", &session.csrf)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::OK
    );
    let request = Request::builder()
        .uri("/api/summary")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}
#[tokio::test]
async fn model_evidence_packages_respect_the_complete_byte_budget() {
    let (state, dir, sessions) = fixture().await;
    let mut graph = state.store.graph("latest").unwrap();
    for n in &mut graph.nodes {
        n.label = format!("membership {}", n.label);
        n.description = "m".repeat(2800);
    }
    graph.gaps = (0..100)
        .map(|_| crate::model::Gap {
            scope: "test".into(),
            description: "g".repeat(4000),
        })
        .collect();
    let auth = state.auth.clone();
    drop(state);
    let store = crate::store::Store::open(&dir.path().join("atlas.redb")).unwrap();
    store.import(&graph).unwrap();
    let app = crate::router(crate::App::new(store, auth).unwrap());
    let request = Request::builder()
        .uri("/api/evidence?q=membership&limit=50")
        .header(
            header::COOKIE,
            format!("__Host-atlas-session={}", sessions[0].0),
        )
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    assert!(body.len() <= 65536);
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(!value["nodes"].as_array().unwrap().is_empty());
    assert!(value["gaps_omitted"].as_u64().unwrap() > 0);
}
#[tokio::test]
async fn empty_project_source_history_and_download_are_available_to_members() {
    let (state, _dir, sessions) = fixture().await;
    let mut graph = state.store.graph("latest").unwrap();
    let mut source = graph
        .nodes
        .iter()
        .find(|n| n.id == "identity")
        .unwrap()
        .clone();
    source.id = "source-fixture".into();
    source.kind = "source".into();
    let file = source
        .evidence
        .locator
        .split('#')
        .next()
        .unwrap()
        .to_string();
    source.description = "Original source text".into();
    source.properties =
        serde_json::from_value(serde_json::json!({"file":file,"line_start":1,"line_end":99999}))
            .unwrap();
    graph.nodes.push(source);
    let revision = state.store.import(&graph).unwrap();
    let app = crate::router(state.clone());
    for path in [
        "/api/subgraph?project=".to_string(),
        format!("/api/source/identity?revision={revision}"),
        "/api/export".into(),
    ] {
        let request = Request::builder()
            .uri(&path)
            .header(
                header::COOKIE,
                format!("__Host-atlas-session={}", sessions[0].0),
            )
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        if path == "/api/export" {
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/zstd");
            assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
        } else {
            let bytes = axum::body::to_bytes(response.into_body(), 100000)
                .await
                .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            if path.starts_with("/api/source") {
                assert_eq!(value["available"], true);
                assert_eq!(value["source"]["description"], "Original source text");
            } else {
                assert!(!value["nodes"].as_array().unwrap().is_empty());
            }
        }
    }
}

#[tokio::test]
async fn directory_filters_and_duplicate_or_partial_exports_fail_closed() {
    let (state, _dir, _sessions) = fixture().await;
    let auth = state.auth.as_ref().unwrap();
    let row = serde_json::json!({"uid":"valid","email":"member@example.com","name":"Member","is_active":true,"type":"internal","groups":["members","admins"]});
    let mut rows = vec![row.clone()];
    for (key, value) in [
        ("is_active", serde_json::json!(false)),
        ("type", serde_json::json!("service_account")),
        ("email", serde_json::json!("other@invalid.com")),
        ("groups", serde_json::json!([])),
    ] {
        let mut invalid = row.clone();
        invalid[key] = value;
        rows.push(invalid);
    }
    let page = |rows: Vec<serde_json::Value>, pages: usize| {
        serde_json::from_value(
            serde_json::json!({"results":rows,"pagination":{"total_pages":pages}}),
        )
        .unwrap()
    };
    let result = auth.directory_members(page(rows, 1)).unwrap();
    assert_eq!(result.len(), 1);
    assert!(result[0].admin);
    assert!(
        auth.directory_members(page(vec![row.clone(), row.clone()], 1))
            .is_err()
    );
    assert!(auth.directory_members(page(vec![row], 2)).is_err());
}

#[tokio::test]
async fn agent_keys_can_use_only_read_only_mcp_and_revocation_still_applies() {
    let (state, _dir, sessions) = fixture().await;
    let mut graph = state.store.graph("latest").unwrap();
    let mut long = graph.nodes[0].clone();
    long.id = "z".repeat(512);
    long.label = "Long ID fixture".into();
    long.properties
        .insert("image".into(), serde_json::json!("example:v1"));
    long.properties
        .insert("large_field".into(), serde_json::json!("x".repeat(5000)));
    graph.nodes.push(long);
    let id = state.store.import(&graph).unwrap();
    let search = crate::search::Search::build(&graph, id.clone())
        .unwrap()
        .into_inner()
        .unwrap();
    let knowledge = crate::knowledge::Knowledge::build(&graph);
    *state.dataset.write().unwrap() = Some(Arc::new(crate::Dataset {
        graph: Arc::new(graph),
        search,
        revision: id,
        knowledge,
    }));
    let app = crate::router(state.clone());
    let (raw, session) = &sessions[0];
    let key_request = Request::builder()
        .method("POST")
        .uri("/api/token")
        .header(header::COOKIE, format!("__Host-atlas-session={raw}"))
        .header(header::ORIGIN, "https://engineering.example.com")
        .header("x-atlas-csrf", &session.csrf)
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(key_request).await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 10000)
        .await
        .unwrap();
    let key: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let key = key["token"].as_str().unwrap();
    let baseline = state.store.get::<String>("latest").unwrap().unwrap();
    for (method, params) in [
        (
            "initialize",
            serde_json::json!({"protocolVersion":"2025-11-25"}),
        ),
        ("tools/list", serde_json::json!({})),
        (
            "tools/call",
            serde_json::json!({"name":"atlas_question","arguments":{"question":"How is access controlled?"}}),
        ),
        (
            "tools/call",
            serde_json::json!({"name":"atlas_record","arguments":{"id":"z".repeat(512)}}),
        ),
    ] {
        let body = serde_json::json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        let req = Request::builder()
            .method("POST")
            .uri("/api/mcp")
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let r = app.clone().oneshot(req).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(r.into_body(), 130000).await.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        if method == "tools/list" {
            let tools = value["result"]["tools"].as_array().unwrap();
            assert_eq!(tools.len(), 6);
            assert!(
                tools
                    .iter()
                    .all(|t| t["annotations"]["readOnlyHint"] == true)
            );
        }
        if method == "tools/call" {
            assert_eq!(value["result"]["isError"], false);
        }
        if method == "tools/call"
            && value["result"]["structuredContent"]
                .get("metadata")
                .is_some()
        {
            assert_eq!(
                value["result"]["structuredContent"]["metadata"]["image"],
                "example:v1"
            );
            assert!(
                value["result"]["structuredContent"]["metadata"]["large_field"]
                    .as_str()
                    .unwrap()
                    .starts_with("Omitted:")
            );
        }

        if method == "tools/call"
            && value["result"]["structuredContent"]
                .get("answer_generated")
                .is_some()
        {
            assert_eq!(value["result"]["isError"], false);
            let context = &value["result"]["structuredContent"];
            assert_eq!(context["answer_generated"], false);
            assert!(!context["evidence"].as_array().unwrap().is_empty());
            assert!(serde_json::to_vec(context).unwrap().len() <= 60000);
        }
    }
    for path in [
        "/api/token",
        "/api/import",
        "/api/scenarios",
        "/api/activate/latest",
    ] {
        let req = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    let req = Request::builder()
        .method("POST")
        .uri("/api/mcp")
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .header(header::ORIGIN, "https://attacker.example")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        state.store.get::<String>("latest").unwrap().unwrap(),
        baseline
    );
    let mut token = state
        .store
        .get::<ApiToken>(&format!("token:{}", hash(key.as_bytes())))
        .unwrap()
        .unwrap();
    token.session.expires = 0;
    state
        .store
        .put(&format!("token:{}", hash(key.as_bytes())), &token)
        .unwrap();
    let req = Request::builder()
        .method("POST")
        .uri("/api/mcp")
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(req).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn every_api_operation_has_a_human_explanation() {
    let (state, _dir, sessions) = fixture().await;
    let response = crate::router(state)
        .oneshot(
            Request::builder()
                .uri("/api/catalog")
                .header(
                    header::COOKIE,
                    format!("__Host-atlas-session={}", sessions[0].0),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 60000)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let routes = value["routes"].as_array().unwrap();
    for part in include_str!("web.rs").split(".route(").skip(1) {
        let route = part
            .trim_start()
            .strip_prefix('"')
            .and_then(|s| s.split('"').next())
            .unwrap_or("");
        if route.starts_with("/api/") {
            assert!(
                routes.iter().any(|r| r[1] == route),
                "Missing human API explanation: {route}"
            );
        }
    }
    assert!(
        routes
            .iter()
            .all(|r| r[2].as_str().is_some_and(|s| !s.is_empty())
                && r[3].as_str().is_some_and(|s| !s.is_empty()))
    );
}

#[tokio::test]
async fn concurrent_capture_activation_keeps_store_and_memory_in_step() {
    let (state, _dir, sessions) = fixture().await;
    let first = state.store.get::<String>("latest").unwrap().unwrap();
    let mut second = state.store.graph(&first).unwrap();
    second.title = "Second capture".into();
    let second = state.store.import(&second).unwrap();
    let app = crate::router(state.clone());
    let request = |id: &str| {
        Request::builder()
            .method("POST")
            .uri(format!("/api/activate/{id}"))
            .header(
                header::COOKIE,
                format!("__Host-atlas-session={}", sessions[0].0),
            )
            .header(header::ORIGIN, "https://engineering.example.com")
            .header("x-atlas-csrf", &sessions[0].1.csrf)
            .body(Body::empty())
            .unwrap()
    };
    let (a, b) = tokio::join!(
        app.clone().oneshot(request(&first)),
        app.oneshot(request(&second))
    );
    assert_eq!(a.unwrap().status(), StatusCode::OK);
    assert_eq!(b.unwrap().status(), StatusCode::OK);
    let active = state.dataset.read().unwrap().clone().unwrap();
    assert_eq!(
        active.revision,
        state.store.get::<String>("latest").unwrap().unwrap()
    );
    assert_eq!(active.revision, active.search.revision);
}

#[tokio::test]
async fn cookie_mcp_protocol_tools_and_scenario_detail_follow_their_contracts() {
    let (state, _dir, sessions) = fixture().await;
    let (raw, session) = &sessions[0];
    let app = crate::router(state.clone());
    let active = state.store.get::<String>("latest").unwrap().unwrap();
    let graph = state.store.graph(&active).unwrap();
    let saved = crate::model::analyze(
        &graph,
        crate::model::Proposal {
            base: active.clone(),
            title: "Change access".into(),
            requirements: String::new(),
            targets: vec!["identity".into()],
        },
        "member@example.com".into(),
        now(),
    )
    .unwrap();
    state.store.scenario(&saved).unwrap();
    let cookie = format!("__Host-atlas-session={raw}");
    let request = |body: serde_json::Value, csrf: bool| {
        let mut r = Request::builder()
            .method("POST")
            .uri("/api/mcp")
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, "https://engineering.example.com")
            .header(header::CONTENT_TYPE, "application/json");
        if csrf {
            r = r.header("x-atlas-csrf", &session.csrf);
        }
        r.body(Body::from(body.to_string())).unwrap()
    };
    let list = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
    assert_eq!(
        app.clone()
            .oneshot(request(list.clone(), false))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.clone()
            .oneshot(request(list, true))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    for (name, args, field) in [
        (
            "atlas_overview",
            serde_json::json!({"project":"Orbit · synthetic example"}),
            "components",
        ),
        ("atlas_changes", serde_json::json!({}), "changes"),
        (
            "atlas_search",
            serde_json::json!({"q":"membership"}),
            "records",
        ),
        (
            "atlas_preview_change",
            serde_json::json!({"title":"Add a permission","targets":["identity"]}),
            "effects",
        ),
    ] {
        let body = serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":args}});
        let response = app.clone().oneshot(request(body, true)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 130000)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["result"]["isError"], false, "{name}");
        assert!(
            !value["result"]["structuredContent"][field]
                .as_array()
                .unwrap()
                .is_empty(),
            "{name}"
        );
    }
    assert_eq!(
        state
            .store
            .list::<crate::model::Scenario>("scenario:")
            .unwrap()
            .len(),
        1
    );
    let notification = serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    let response = app
        .clone()
        .oneshot(request(notification, true))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert!(
        axum::body::to_bytes(response.into_body(), 1000)
            .await
            .unwrap()
            .is_empty()
    );
    for (body, code) in [
        (
            serde_json::json!({"jsonrpc":"2.0","id":3,"method":"not-a-method"}),
            -32601,
        ),
        (
            serde_json::json!({"jsonrpc":"1.0","id":3,"method":"ping"}),
            -32600,
        ),
    ] {
        let response = app.clone().oneshot(request(body, true)).await.unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 10000)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["error"]["code"], code);
    }
    let get = |path: String| {
        Request::builder()
            .uri(path)
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap()
    };
    let response = app.clone().oneshot(get("/api/mcp".into())).await.unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let response = app
        .clone()
        .oneshot(get(format!("/api/scenario/{}", saved.id)))
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 30000)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["revision"], active);
    assert!(
        value["effects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["title"] == "API gateway")
    );
    let mut future = graph.clone();
    future.title = "Prepared but not active".into();
    state.store.import(&future).unwrap();
    let response = app
        .clone()
        .oneshot(get(format!("/api/diff?base={active}")))
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 30000)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["candidate"], active);
    assert_eq!(value["counts"]["changed"], 0);
    let response = app
        .oneshot(get("/api/diff?base=latest".into()))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}
