use crate::{Candidate, Document, fuse, validate_vector};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use engineering_atlas::{
    model::{Graph, hash},
    search::Search,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

pub struct MemorySearch {
    rows: Vec<(String, String, Vec<f32>, f64)>,
}
impl MemorySearch {
    pub fn build(docs: &[Document]) -> Result<Self> {
        let mut rows = Vec::with_capacity(docs.len());
        for doc in docs {
            validate_vector(&doc.embedding)?;
            let norm = doc
                .embedding
                .iter()
                .map(|&v| f64::from(v).powi(2))
                .sum::<f64>()
                .sqrt();
            rows.push((
                doc.node.id.clone(),
                doc.node.evidence.source.clone(),
                doc.embedding.clone(),
                norm,
            ));
        }
        Ok(Self { rows })
    }
    pub fn search(&self, vector: &[f32], project: &str, limit: usize) -> Result<Vec<String>> {
        validate_vector(vector)?;
        ensure!((1..=100).contains(&limit), "invalid result limit");
        let norm = vector
            .iter()
            .map(|&v| f64::from(v).powi(2))
            .sum::<f64>()
            .sqrt();
        let mut ranks: Vec<_> = self
            .rows
            .iter()
            .filter(|row| project.is_empty() || row.1 == project)
            .map(|row| {
                let dot: f64 = row
                    .2
                    .iter()
                    .zip(vector)
                    .map(|(&a, &b)| f64::from(a) * f64::from(b))
                    .sum();
                (1.0 - dot / (row.3 * norm), row.0.as_str())
            })
            .collect();
        let compare =
            |a: &(f64, &str), b: &(f64, &str)| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(b.1));
        if ranks.len() > limit {
            ranks.select_nth_unstable_by(limit, compare);
            ranks.truncate(limit);
        }
        ranks.sort_by(compare);
        Ok(ranks.into_iter().map(|r| r.1.to_string()).collect())
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Text,
    Vector,
    Hybrid,
    Memory,
    HybridMemory,
}
fn default_depth() -> usize {
    5
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    mode: Mode,
    #[serde(default = "default_depth")]
    depth: usize,
    question: String,
    #[serde(default)]
    project: String,
    #[serde(default)]
    embedding: Vec<f32>,
}
#[derive(Deserialize)]
pub struct EvaluationBundle {
    pub graph: Graph,
    pub documents: Vec<Document>,
}

pub struct Evaluation {
    text: Search,
    _candidate: Candidate,
    read_connections: Vec<tokio::sync::Mutex<turso::Connection>>,
    next_connection: AtomicUsize,
    memory: MemorySearch,
    token_hash: String,
    projects: HashMap<String, String>,
}
impl Evaluation {
    pub async fn build(
        bundle: EvaluationBundle,
        path: &std::path::Path,
        token: &str,
    ) -> Result<Self> {
        ensure!(!path.exists(), "use a fresh evaluation database");
        ensure!(
            token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()),
            "use a random 32-byte hex token"
        );
        bundle.graph.validate()?;
        ensure!(
            bundle.graph.nodes.len() == bundle.documents.len(),
            "document count mismatch"
        );
        for (node, doc) in bundle.graph.nodes.iter().zip(&bundle.documents) {
            ensure!(
                serde_json::to_value(node)? == serde_json::to_value(&doc.node)?,
                "document content mismatch"
            );
        }
        let candidate = Candidate::open(path).await?;
        ensure!(
            candidate.upsert(&bundle.documents).await? == bundle.documents.len(),
            "incomplete vector import"
        );
        let read_connections = (0..8)
            .map(|_| candidate.db.connect().map(tokio::sync::Mutex::new))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let memory = MemorySearch::build(&bundle.documents)?;
        let text = Search::build(&bundle.graph, bundle.graph.digest()?)?
            .into_inner()
            .map_err(|_| anyhow::anyhow!("search lock"))?;
        let projects = bundle
            .graph
            .nodes
            .iter()
            .map(|n| (n.id.clone(), n.evidence.source.clone()))
            .collect();
        Ok(Self {
            text,
            _candidate: candidate,
            read_connections,
            next_connection: AtomicUsize::new(0),
            memory,
            token_hash: hash(token.as_bytes()),
            projects,
        })
    }
    pub async fn search(&self, q: Query) -> Result<Value> {
        ensure!(
            !q.question.trim().is_empty() && q.question.len() <= 2000 && q.project.len() <= 200,
            "invalid query size"
        );
        ensure!([5, 20].contains(&q.depth), "use depth five or twenty");
        let start = Instant::now();
        let ids = match q.mode {
            Mode::Text => self
                .text
                .query_in_project(&q.question, &q.project, q.depth)?,
            Mode::Memory => self.memory.search(&q.embedding, &q.project, q.depth)?,
            Mode::HybridMemory => fuse(
                &self.text.query_in_project(&q.question, &q.project, 20)?,
                &self.memory.search(&q.embedding, &q.project, 20)?,
                q.depth,
            ),
            Mode::Vector | Mode::Hybrid => {
                // Eight read connections cover the evaluated maximum concurrency.
                let index = self.next_connection.fetch_add(1, Ordering::Relaxed)
                    % self.read_connections.len();
                let conn = self.read_connections[index].lock().await;
                let vector = crate::vector_query(
                    &conn,
                    &q.embedding,
                    &q.project,
                    if matches!(q.mode, Mode::Hybrid) {
                        20
                    } else {
                        q.depth
                    },
                )
                .await?;
                if matches!(q.mode, Mode::Hybrid) {
                    fuse(
                        &self.text.query_in_project(&q.question, &q.project, 20)?,
                        &vector,
                        q.depth,
                    )
                } else {
                    vector
                }
            }
        };
        let retrieval_ms = start.elapsed().as_secs_f64() * 1000.0;
        ensure!(
            ids.iter().all(|id| self
                .projects
                .get(id)
                .is_some_and(|p| q.project.is_empty() || p == &q.project)),
            "invalid result scope"
        );
        Ok(json!({"ids":ids,"retrieval_ms":retrieval_ms}))
    }
    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/search", post(search))
            .layer(DefaultBodyLimit::max(16384))
            .with_state(self)
    }
}
async fn search(
    State(state): State<Arc<Evaluation>>,
    headers: HeaderMap,
    Json(query): Json<Query>,
) -> Result<Json<Value>, (StatusCode, &'static str)> {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if headers.contains_key("origin")
        || !token.is_some_and(|t| hash(t.as_bytes()) == state.token_hash)
    {
        return Err((StatusCode::UNAUTHORIZED, "evaluation token required"));
    }
    state
        .search(query)
        .await
        .map(Json)
        .map_err(|_| (StatusCode::BAD_REQUEST, "evaluation query failed"))
}

pub async fn serve(bundle: &str, path: &std::path::Path, token: &str) -> Result<()> {
    let bytes = std::fs::read(bundle)?;
    let bundle_hash = hash(&bytes);
    let bundle: EvaluationBundle = serde_json::from_slice(&bytes)?;
    let records = bundle.documents.len();
    let state = Arc::new(Evaluation::build(bundle, path, token).await?);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    println!(
        "{}",
        json!({"ready":true,"url":format!("http://{}",listener.local_addr()?),"records":records,"bundle_sha256":bundle_hash})
    );
    std::io::Write::flush(&mut std::io::stdout())?;
    axum::serve(listener, state.router())
        .await
        .context("evaluation server")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    #[tokio::test]
    async fn http_auth_modes_bounds_and_parallel_reads() -> Result<()> {
        let graph: Graph = serde_json::from_str(include_str!("../../../examples/demo.json"))?;
        let docs = graph
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let mut v = vec![0.0; 384];
                v[i] = 1.0;
                Document {
                    node: n.clone(),
                    embedding: v,
                }
            })
            .collect();
        let dir = tempfile::tempdir()?;
        let token = "a".repeat(64);
        let state = Arc::new(
            Evaluation::build(
                EvaluationBundle {
                    graph,
                    documents: docs,
                },
                &dir.path().join("http.db"),
                &token,
            )
            .await?,
        );
        let app = state.router();
        let mut vector = vec![0.0; 384];
        vector[0] = 1.0;
        let request = |mode: &str, auth: bool, origin: bool, embedding: &[f32], project: &str| {
            let mut req = Request::builder()
                .method("POST")
                .uri("/search")
                .header("content-type", "application/json");
            if auth {
                req = req.header("authorization", format!("Bearer {token}"));
            }
            if origin {
                req = req.header("origin", "https://outside.example");
            }
            req.body(Body::from(
                json!({"mode":mode,"question":"workspace","embedding":embedding,"project":project})
                    .to_string(),
            ))
            .unwrap()
        };
        assert_eq!(
            app.clone()
                .oneshot(request("text", false, false, &[], ""))
                .await?
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            app.clone()
                .oneshot(request("text", true, true, &[], ""))
                .await?
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            app.clone()
                .oneshot(request("memory", true, false, &[1.0], ""))
                .await?
                .status(),
            StatusCode::BAD_REQUEST
        );
        for mode in ["text", "vector", "hybrid", "memory", "hybrid_memory"] {
            assert_eq!(
                app.clone()
                    .oneshot(request(mode, true, false, &vector, ""))
                    .await?
                    .status(),
                StatusCode::OK
            );
        }
        let response = app
            .clone()
            .oneshot(request("hybrid", true, false, &vector, "missing"))
            .await?;
        let body = axum::body::to_bytes(response.into_body(), 16384).await?;
        assert_eq!(serde_json::from_slice::<Value>(&body)?["ids"], json!([]));
        let mut jobs = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let router = app.clone();
            let req = request("vector", true, false, &vector, "");
            jobs.spawn(async move {
                let response = router.oneshot(req).await?;
                anyhow::Ok(axum::body::to_bytes(response.into_body(), 16384).await?)
            });
        }
        let mut first = None;
        while let Some(row) = jobs.join_next().await {
            let ids = serde_json::from_slice::<Value>(&row??)?["ids"].clone();
            if let Some(expected) = &first {
                assert_eq!(&ids, expected);
            } else {
                first = Some(ids);
            }
        }
        Ok(())
    }
    #[tokio::test]
    async fn memory_and_turso_agree_on_exact_vectors_and_project_scope() -> Result<()> {
        let graph: Graph = serde_json::from_str(include_str!("../../../examples/demo.json"))?;
        let docs: Vec<_> = graph
            .nodes
            .iter()
            .take(5)
            .enumerate()
            .map(|(i, n)| {
                let mut v = vec![0.0; 384];
                v[i] = 1.0;
                Document {
                    node: n.clone(),
                    embedding: v,
                }
            })
            .collect();
        let memory = MemorySearch::build(&docs)?;
        let dir = tempfile::tempdir()?;
        let candidate = Candidate::open(&dir.path().join("vectors.db")).await?;
        candidate.upsert(&docs).await?;
        for doc in &docs {
            assert_eq!(
                memory.search(&doc.embedding, "", 5)?,
                candidate.search(&doc.embedding, "", 5).await?
            );
        }
        assert!(memory.search(&docs[0].embedding, "missing", 5)?.is_empty());
        assert!(memory.search(&[0.0; 384], "", 5).is_err());
        Ok(())
    }
}
