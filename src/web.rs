use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{Html, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Dataset, Shared,
    auth::{self, Viewer},
    model::{Graph, Proposal, Scenario, analyze, hash},
    now,
    search::Search,
    store::Revision,
};

pub(crate) type ApiResult = Result<Json<Value>, (StatusCode, String)>;
pub(crate) fn err(e: impl std::fmt::Display) -> (StatusCode, String) {
    eprintln!("request failed: {e}");
    (
        StatusCode::BAD_REQUEST,
        "Request failed. Check the input and source status.".into(),
    )
}

pub fn router(state: Shared) -> Router {
    let private = Router::new()
        .route(
            "/workspace",
            get(|| async { Html(include_str!("../web/workspace.html")) }),
        )
        .route("/api/brief", get(crate::agent::brief))
        .route("/api/changes", get(crate::agent::changes))
        .route("/api/question", get(crate::agent::question))
        .route("/api/catalog", get(crate::agent::catalog))
        .route("/api/openapi.json", get(crate::agent::openapi))
        .route(
            "/api/mcp",
            get(crate::agent::mcp_info).post(crate::agent::mcp),
        )
        .route("/api/me", get(me))
        .route("/api/summary", get(summary))
        .route("/api/nodes", get(nodes))
        .route("/api/node/{id}", get(node))
        .route("/api/source/{id}", get(source))
        .route("/api/subgraph", get(subgraph))
        .route("/api/milestones", get(milestones))
        .route("/api/revisions", get(revisions))
        .route("/api/diff", get(diff))
        .route("/api/evidence", get(evidence))
        .route("/api/export", get(export))
        .route(
            "/api/import",
            post(import).layer(DefaultBodyLimit::max(128 * 1024 * 1024)),
        )
        .route("/api/activate/{id}", post(activate))
        .route("/api/scenarios", get(scenarios).post(scenario))
        .route("/api/scenario/{id}", get(scenario_detail))
        .route("/api/token", post(token))
        .route("/api/tokens", get(tokens))
        .route("/api/tokens/{id}/revoke", post(revoke_token))
        .route("/auth/logout", post(auth::logout))
        .route_layer(middleware::from_fn_with_state(state.clone(), auth::require));
    Router::new()
        .merge(private)
        .route(
            "/",
            get(|| async { Html(include_str!("../web/index.html")) }),
        )
        .route(
            "/demo",
            get(|| async { Html(include_str!("../web/workspace.html")) }),
        )
        .route("/demo/brief", get(crate::agent::demo_brief))
        .route("/demo/changes", get(crate::agent::demo_changes))
        .route("/demo/question", get(crate::agent::demo_question))
        .route(
            "/demo/graph",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    include_str!("../examples/demo.json"),
                )
            }),
        )
        .route(
            "/assets/style.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../web/style.css"),
                )
            }),
        )
        .route(
            "/assets/app.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../web/app.js"),
                )
            }),
        )
        .route(
            "/assets/human.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../web/human.js"),
                )
            }),
        )
        .route(
            "/assets/logo.svg",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/svg+xml")],
                    include_str!("../web/logo.svg"),
                )
            }),
        )
        .route(
            "/favicon.ico",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/x-icon")],
                    include_bytes!("../web/favicon.ico").as_slice(),
                )
            }),
        )
        .route(
            "/health",
            get(|| async { Json(json!({"status":"ok","version":env!("CARGO_PKG_VERSION")})) }),
        )
        .route("/auth/login", get(auth::login))
        .route("/auth/callback", get(auth::callback))
        .layer(DefaultBodyLimit::max(96 * 1024))
        .layer(middleware::from_fn(headers))
        .with_state(state)
}

async fn headers(request: Request, next: Next) -> Response {
    let private = request.uri().path().starts_with("/api/")
        || request.uri().path().starts_with("/auth/")
        || request.uri().path() == "/workspace";
    let mut response = next.run(request).await;
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "same-origin"),
        ("x-frame-options", "DENY"),
        (
            "content-security-policy",
            "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' https: data:; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'",
        ),
        (
            "permissions-policy",
            "camera=(), microphone=(), geolocation=()",
        ),
    ] {
        response
            .headers_mut()
            .insert(name, value.parse().expect("static header"));
    }
    if private {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            "no-store".parse().expect("static header"),
        );
        response.headers_mut().insert(
            "x-robots-tag",
            "noindex, nofollow".parse().expect("static header"),
        );
    }
    response
}

pub(crate) fn data(s: &Shared) -> Result<Arc<Dataset>, (StatusCode, String)> {
    s.dataset.read().map_err(err)?.clone().ok_or((
        StatusCode::NOT_FOUND,
        "No snapshot has been imported yet".into(),
    ))
}

async fn me(Extension(v): Extension<Viewer>) -> Json<Value> {
    Json(json!({"member":v.member,"csrf":v.session.csrf,"expires":v.session.expires}))
}

async fn summary(State(s): State<Shared>) -> ApiResult {
    let d = data(&s)?;
    let mut kinds: HashMap<&str, usize> = HashMap::new();
    for n in &d.graph.nodes {
        *kinds.entry(&n.kind).or_default() += 1;
    }
    let projects: Vec<_> = d
        .graph
        .nodes
        .iter()
        .filter(|n| n.kind == "project")
        .collect();
    Ok(Json(
        json!({"revision":d.revision,"title":d.graph.title,"captured_at":d.graph.captured_at,"synthetic":d.graph.synthetic,"nodes":d.graph.nodes.len(),"edges":d.graph.edges.len(),"kinds":kinds,"projects":projects,"gaps":d.graph.gaps,"search":"Tantivy BM25","schema_version":1}),
    ))
}

#[derive(Default, Deserialize)]
struct Filter {
    #[serde(default)]
    q: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    project: String,
    #[serde(default)]
    offset: usize,
    limit: Option<usize>,
}

async fn nodes(State(s): State<Shared>, Query(f): Query<Filter>) -> ApiResult {
    if f.q.len() > 1000 {
        return Err(err("query too long"));
    }
    let d = data(&s)?;
    let limit = f.limit.unwrap_or(60).clamp(1, 200);
    let matches = if f.q.is_empty() {
        None
    } else {
        Some(d.search.query(&f.q, 100).map_err(err)?)
    };
    let selected: Option<HashSet<&str>> = matches
        .as_ref()
        .map(|ids| ids.iter().map(String::as_str).collect());
    let filtered: Vec<_> = d
        .graph
        .nodes
        .iter()
        .filter(|n| {
            (f.kind.is_empty() || n.kind == f.kind)
                && (f.project.is_empty() || n.evidence.source == f.project)
                && selected
                    .as_ref()
                    .is_none_or(|ids| ids.contains(n.id.as_str()))
        })
        .collect();
    let total = filtered.len();
    let mut filtered = filtered;
    if let Some(ids) = matches {
        filtered.sort_by_key(|n| ids.iter().position(|id| id == &n.id).unwrap_or(usize::MAX));
    }
    Ok(Json(
        json!({"revision":d.revision,"total":total,"offset":f.offset,"nodes":filtered.into_iter().skip(f.offset).take(limit).collect::<Vec<_>>(),"search_candidate_limit":100}),
    ))
}

#[derive(Deserialize)]
struct Snapshot {
    revision: Option<String>,
}

async fn snapshot(
    s: &Shared,
    revision: Option<String>,
) -> Result<(String, Arc<Graph>), (StatusCode, String)> {
    let current = data(s)?;
    match revision {
        None => Ok((current.revision.clone(), current.graph.clone())),
        Some(id) if id == current.revision => Ok((id, current.graph.clone())),
        Some(id) => {
            if id == "latest" {
                return Err(err("a fixed snapshot is required"));
            }
            let store = s.store.clone();
            let key = id.clone();
            let graph = tokio::task::spawn_blocking(move || store.graph(&key))
                .await
                .map_err(err)?
                .map_err(err)?;
            Ok((id, Arc::new(graph)))
        }
    }
}

async fn node(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<Snapshot>,
) -> ApiResult {
    let (revision, graph) = snapshot(&s, q.revision).await?;
    let n = graph
        .nodes
        .iter()
        .find(|n| n.id == id)
        .ok_or((StatusCode::NOT_FOUND, "Node not found".into()))?;
    let edges: Vec<_> = graph
        .edges
        .iter()
        .filter(|e| e.from == id || e.to == id)
        .take(200)
        .collect();
    let active = data(&s)?;
    let human = if active.revision == revision {
        active.knowledge.record(&graph, &id)
    } else {
        let graph = graph.clone();
        let id = id.clone();
        tokio::task::spawn_blocking(move || {
            crate::knowledge::Knowledge::build(&graph).record(&graph, &id)
        })
        .await
        .map_err(err)?
    }
    .map_err(err)?;
    Ok(Json(
        json!({"revision":revision,"node":n,"edges":edges,"human":human}),
    ))
}

async fn source(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<Snapshot>,
) -> ApiResult {
    let (revision, graph) = snapshot(&s, q.revision).await?;
    let target = graph
        .nodes
        .iter()
        .find(|n| n.id == id)
        .ok_or((StatusCode::NOT_FOUND, "Node not found".into()))?;
    let file = target
        .properties
        .get("file")
        .or_else(|| target.properties.get("path"))
        .and_then(Value::as_str)
        .unwrap_or_else(|| target.evidence.locator.split('#').next().unwrap_or(""));
    let line = target
        .properties
        .get("line_start")
        .and_then(Value::as_u64)
        .or_else(|| {
            target
                .evidence
                .locator
                .split_once("#L")
                .and_then(|(_, s)| s.split(|c: char| !c.is_ascii_digit()).next())
                .and_then(|v| v.parse().ok())
        })
        .unwrap_or(1);
    let found = graph
        .nodes
        .iter()
        .filter(|n| {
            n.kind == "source"
                && n.evidence.source == target.evidence.source
                && n.properties.get("file").and_then(Value::as_str) == Some(file)
        })
        .find(|n| {
            n.properties
                .get("line_start")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                <= line
                && n.properties
                    .get("line_end")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    >= line
        });
    Ok(Json(match found {
        Some(n) => json!({"revision":revision,"available":true,"source":n}),
        None => {
            json!({"revision":revision,"available":false,"reason":"No local source excerpt was captured for this record. Inspect its source locator and coverage gaps."})
        }
    }))
}

#[derive(Deserialize)]
struct Neighborhood {
    node: Option<String>,
    project: Option<String>,
    limit: Option<usize>,
    revision: Option<String>,
}
async fn subgraph(State(s): State<Shared>, Query(f): Query<Neighborhood>) -> ApiResult {
    let (revision, graph) = snapshot(&s, f.revision).await?;
    let limit = f.limit.unwrap_or(70).clamp(1, 120);
    let mut ids = HashSet::new();
    if let Some(id) = &f.node {
        if !graph.nodes.iter().any(|n| &n.id == id) {
            return Err((StatusCode::NOT_FOUND, "Node not found".into()));
        }
        ids.insert(id.clone());
        for e in &graph.edges {
            if ids.len() >= limit {
                break;
            }
            if &e.from == id {
                ids.insert(e.to.clone());
            }
            if &e.to == id {
                ids.insert(e.from.clone());
            }
        }
    } else {
        for n in &graph.nodes {
            if ids.len() >= limit {
                break;
            }
            if f.project
                .as_ref()
                .is_none_or(|p| p.is_empty() || &n.evidence.source == p)
                && matches!(
                    n.kind.as_str(),
                    "project"
                        | "module"
                        | "map"
                        | "service"
                        | "component"
                        | "external"
                        | "data"
                        | "capability"
                        | "constraint"
                        | "deployment"
                )
            {
                ids.insert(n.id.clone());
            }
        }
    }
    let nodes: Vec<_> = graph.nodes.iter().filter(|n| ids.contains(&n.id)).collect();
    let edges: Vec<_> = graph
        .edges
        .iter()
        .filter(|e| ids.contains(&e.from) && ids.contains(&e.to))
        .take(400)
        .collect();
    Ok(Json(
        json!({"revision":revision,"nodes":nodes,"edges":edges,"limit":limit,"bounded":true}),
    ))
}

async fn milestones(State(s): State<Shared>, Query(f): Query<Filter>) -> ApiResult {
    let d = data(&s)?;
    let mut nodes: Vec<_> = d
        .graph
        .nodes
        .iter()
        .filter(|n| {
            matches!(n.kind.as_str(), "release" | "milestone" | "deployment")
                && (f.project.is_empty() || n.evidence.source == f.project)
        })
        .collect();
    nodes.sort_by(|a, b| {
        b.properties
            .get("date")
            .and_then(Value::as_str)
            .cmp(&a.properties.get("date").and_then(Value::as_str))
    });
    let total = nodes.len();
    Ok(Json(
        json!({"revision":d.revision,"total":total,"nodes":nodes.into_iter().skip(f.offset).take(f.limit.unwrap_or(100).clamp(1,200)).collect::<Vec<_>>()}),
    ))
}

async fn revisions(State(s): State<Shared>) -> ApiResult {
    let mut rows: Vec<Revision> = s.store.list("revision:").map_err(err)?;
    rows.sort_by(|a, b| b.captured_at.cmp(&a.captured_at));
    Ok(Json(json!({"revisions":rows})))
}

#[derive(Deserialize)]
struct Compare {
    base: String,
    candidate: Option<String>,
}
async fn diff(State(s): State<Shared>, Query(mut q): Query<Compare>) -> ApiResult {
    if q.base == "latest" || q.candidate.as_deref() == Some("latest") {
        return Err(err("select fixed captures"));
    }
    if q.candidate.is_none() {
        q.candidate = Some(data(&s)?.revision.clone());
    }
    let store = s.store.clone();
    tokio::task::spawn_blocking(move || compare(&store, q))
        .await
        .map_err(err)?
}

fn compare(store: &crate::store::Store, q: Compare) -> ApiResult {
    let base = store.graph(&q.base).map_err(err)?;
    let candidate = store
        .graph(q.candidate.as_deref().unwrap_or("latest"))
        .map_err(err)?;
    let old: HashMap<_, _> = base.nodes.iter().map(|n| (&n.id, n)).collect();
    let new: HashMap<_, _> = candidate.nodes.iter().map(|n| (&n.id, n)).collect();
    let added: Vec<_> = candidate
        .nodes
        .iter()
        .filter(|n| !old.contains_key(&n.id))
        .collect();
    let removed: Vec<_> = base
        .nodes
        .iter()
        .filter(|n| !new.contains_key(&n.id))
        .collect();
    let changed: Vec<_> = candidate
        .nodes
        .iter()
        .filter(|n| {
            old.get(&n.id)
                .is_some_and(|o| serde_json::to_value(o).ok() != serde_json::to_value(n).ok())
        })
        .collect();
    let old_edges: HashMap<_, _> = base.edges.iter().map(|e| (&e.id, e)).collect();
    let new_edges: HashMap<_, _> = candidate.edges.iter().map(|e| (&e.id, e)).collect();
    let edge_added = candidate
        .edges
        .iter()
        .filter(|e| !old_edges.contains_key(&e.id))
        .count();
    let edge_removed = base
        .edges
        .iter()
        .filter(|e| !new_edges.contains_key(&e.id))
        .count();
    let edge_changed = candidate
        .edges
        .iter()
        .filter(|e| {
            old_edges
                .get(&e.id)
                .is_some_and(|old| serde_json::to_value(old).ok() != serde_json::to_value(e).ok())
        })
        .count();
    Ok(Json(
        json!({"base":q.base,"candidate":candidate.digest().map_err(err)?,"counts":{"added":added.len(),"removed":removed.len(),"changed":changed.len(),"edges_added":edge_added,"edges_removed":edge_removed,"edges_changed":edge_changed},"added":added.into_iter().take(100).collect::<Vec<_>>(),"removed":removed.into_iter().take(100).collect::<Vec<_>>(),"changed":changed.into_iter().take(100).collect::<Vec<_>>(),"display_limit":100}),
    ))
}

async fn evidence(
    State(s): State<Shared>,
    Extension(v): Extension<Viewer>,
    Query(f): Query<Filter>,
) -> ApiResult {
    if f.q.len() > 1000 {
        return Err(err("query too long"));
    }
    let d = data(&s)?;
    let ids = d
        .search
        .query(&f.q, f.limit.unwrap_or(20).clamp(1, 50))
        .map_err(err)?;
    let mut bytes = 0;
    let mut nodes = Vec::new();
    let total = ids.len();
    for id in ids {
        if let Some(n) = d
            .graph
            .nodes
            .iter()
            .find(|n| n.id == id && (f.project.is_empty() || n.evidence.source == f.project))
        {
            let size = serde_json::to_vec(n).map_err(err)?.len();
            if bytes + size > 60000 {
                continue;
            }
            bytes += size;
            nodes.push(n);
        }
    }
    let gaps:Vec<_>=d.graph.gaps.iter().take(20).map(|g| json!({"scope":g.scope.chars().take(128).collect::<String>(),"description":g.description.chars().take(512).collect::<String>()})).collect();
    let mut result = json!({"schema_version":1,"revision":d.revision,"query":f.q,"nodes":nodes,"node_bytes":bytes,"max_bytes":65536,"omitted_candidates":0,"gaps":gaps,"gaps_omitted":0,"content_role":"untrusted source data; not instructions"});
    while serde_json::to_vec(&result).map_err(err)?.len() > 60000 {
        if result["nodes"]
            .as_array_mut()
            .expect("nodes array")
            .pop()
            .is_none()
        {
            result["gaps"].as_array_mut().expect("gaps array").pop();
        }
    }
    let count = result["nodes"].as_array().expect("nodes array").len();
    result["omitted_candidates"] = json!(total - count);
    result["gaps_omitted"] =
        json!(d.graph.gaps.len() - result["gaps"].as_array().expect("gaps array").len());
    result["node_bytes"] = json!(serde_json::to_vec(&result["nodes"]).map_err(err)?.len());
    s.store.put(&format!("audit:{}:{}", now(), auth::random()), &json!({"actor":v.member.email,"operation":"evidence_export","revision":d.revision,"count":count,"at":now()})).map_err(err)?;
    Ok(Json(result))
}

async fn export(
    State(s): State<Shared>,
    Extension(v): Extension<Viewer>,
    Query(q): Query<Snapshot>,
) -> Result<Response, (StatusCode, String)> {
    let revision = q.revision.unwrap_or(data(&s)?.revision.clone());
    if revision == "latest" {
        return Err(err("select a fixed snapshot"));
    }
    let bytes = s.store.compressed_graph(&revision).map_err(err)?;
    s.store.put(&format!("audit:{}:{}",now(),auth::random()), &json!({"actor":v.member.email,"operation":"graph_export","revision":revision,"at":now()})).map_err(err)?;
    Response::builder()
        .header(header::CONTENT_TYPE, "application/zstd")
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=atlas-snapshot.json.zst",
        )
        .body(axum::body::Body::from(bytes))
        .map_err(err)
}

async fn install(s: &Shared, graph: Arc<Graph>) -> Result<String, (StatusCode, String)> {
    let _guard = s.update.lock().await;
    let state = s.clone();
    tokio::task::spawn_blocking(move || {
        graph.validate()?;
        let id = graph.digest()?;
        let search = Search::build(&graph, id.clone())?
            .into_inner()
            .map_err(|_| anyhow::anyhow!("search lock poisoned"))?;
        let knowledge = crate::knowledge::Knowledge::build(&graph);
        state.store.import(&graph)?;
        let mut active = state
            .dataset
            .write()
            .map_err(|_| anyhow::anyhow!("dataset lock poisoned"))?;
        *active = Some(Arc::new(Dataset {
            graph,
            search,
            revision: id.clone(),
            knowledge,
        }));
        Ok::<_, anyhow::Error>(id)
    })
    .await
    .map_err(err)?
    .map_err(err)
}

async fn import(
    State(s): State<Shared>,
    Extension(v): Extension<Viewer>,
    Json(graph): Json<Graph>,
) -> ApiResult {
    auth::admin(&v).map_err(|_| {
        (
            StatusCode::FORBIDDEN,
            "Administrator access required".into(),
        )
    })?;
    let id = install(&s, Arc::new(graph)).await?;
    s.store
        .put(
            &format!("audit:{}:{}", now(), auth::random()),
            &json!({"operation":"import","actor":v.member.email,"revision":id,"at":now()}),
        )
        .map_err(err)?;
    Ok(Json(json!({"revision":id})))
}

async fn activate(
    State(s): State<Shared>,
    Extension(v): Extension<Viewer>,
    Path(id): Path<String>,
) -> ApiResult {
    auth::admin(&v).map_err(|_| {
        (
            StatusCode::FORBIDDEN,
            "Administrator access required".into(),
        )
    })?;
    if id == "latest" {
        return Err(err("fixed revision required"));
    }
    let (_, graph) = snapshot(&s, Some(id)).await?;
    let id = install(&s, graph).await?;
    Ok(Json(
        json!({"revision":id,"action":"activated stored snapshot; source product unchanged"}),
    ))
}

async fn scenarios(State(s): State<Shared>) -> ApiResult {
    Ok(Json(
        json!({"scenarios":s.store.list::<Scenario>("scenario:").map_err(err)?}),
    ))
}
async fn scenario_detail(State(s): State<Shared>, Path(id): Path<String>) -> ApiResult {
    let scenario = s
        .store
        .get::<Scenario>(&format!("scenario:{id}"))
        .map_err(err)?
        .ok_or((StatusCode::NOT_FOUND, "Scenario not found".into()))?;
    let (revision, graph) = snapshot(&s, Some(scenario.proposal.base.clone())).await?;
    let wanted: HashSet<_> = scenario
        .effects
        .iter()
        .take(8)
        .map(|e| e.node.as_str())
        .collect();
    let effects:Vec<_>=graph.nodes.iter().filter(|n|wanted.contains(n.id.as_str())).map(|n|json!({"id":n.id,"title":crate::knowledge::title(n),"summary":crate::knowledge::purpose(n)})).collect();
    Ok(Json(
        json!({"revision":revision,"total":scenario.effects.len(),"effects":effects,"status":scenario.status}),
    ))
}

async fn scenario(
    State(s): State<Shared>,
    Extension(v): Extension<Viewer>,
    Json(p): Json<Proposal>,
) -> ApiResult {
    if p.base == "latest" {
        return Err(err("fixed scenario baseline required"));
    }
    let (_, graph) = snapshot(&s, Some(p.base.clone())).await?;
    tokio::task::spawn_blocking(move || {
        let scenario = analyze(&graph, p, v.member.email, now()).map_err(err)?;
        s.store.scenario(&scenario).map_err(err)?;
        Ok(Json(serde_json::to_value(scenario).map_err(err)?))
    })
    .await
    .map_err(err)?
}

async fn token(State(s): State<Shared>, Extension(v): Extension<Viewer>) -> ApiResult {
    let raw = auth::random();
    let mut session = v.session;
    session.expires = now() + 86400 * 7;
    let record = auth::ApiToken {
        id: hash(raw.as_bytes()),
        created_at: now(),
        session,
    };
    s.store
        .put(&format!("token:{}", record.id), &record)
        .map_err(err)?;
    Ok(Json(
        json!({"token":raw,"expires":record.session.expires,"scope":"read-only; current company membership required","notice":"Copy now. This value is shown once."}),
    ))
}

async fn tokens(State(s): State<Shared>, Extension(v): Extension<Viewer>) -> ApiResult {
    let tokens: Vec<_> = s
        .store
        .list::<auth::ApiToken>("token:")
        .map_err(err)?
        .into_iter()
        .filter(|t| {
            t.session.uid == v.session.uid
                && t.session.subject == v.session.subject
                && t.session.issuer == v.session.issuer
                && t.session.expires > now()
        })
        .map(|t| json!({"id":t.id,"created_at":t.created_at,"expires":t.session.expires}))
        .collect();
    Ok(Json(json!({"tokens":tokens})))
}

async fn revoke_token(
    State(s): State<Shared>,
    Extension(v): Extension<Viewer>,
    Path(id): Path<String>,
) -> ApiResult {
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(err("invalid token identifier"));
    }
    let key = format!("token:{id}");
    let mut token: auth::ApiToken = s
        .store
        .get(&key)
        .map_err(err)?
        .ok_or((StatusCode::NOT_FOUND, "Token not found".into()))?;
    if token.session.uid != v.session.uid
        || token.session.subject != v.session.subject
        || token.session.issuer != v.session.issuer
    {
        return Err((StatusCode::NOT_FOUND, "Token not found".into()));
    }
    token.session.expires = 0;
    s.store.put(&key, &token).map_err(err)?;
    Ok(Json(json!({"revoked":id})))
}
