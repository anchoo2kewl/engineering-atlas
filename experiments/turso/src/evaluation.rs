use crate::{Candidate, Document, fuse, validate_vector};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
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
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::{Semaphore, SemaphorePermit};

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

struct ReadPool {
    free: Mutex<Vec<turso::Connection>>,
    permits: Semaphore,
}
struct ReadLease<'a> {
    connection: Option<turso::Connection>,
    pool: &'a ReadPool,
    _permit: SemaphorePermit<'a>,
}
impl ReadPool {
    async fn take(&self) -> Result<ReadLease<'_>> {
        let permit = self.permits.acquire().await?;
        let connection = self
            .free
            .lock()
            .map_err(|_| anyhow::anyhow!("read pool poisoned"))?
            .pop()
            .context("read connection missing")?;
        Ok(ReadLease {
            connection: Some(connection),
            pool: self,
            _permit: permit,
        })
    }
}
impl Drop for ReadLease<'_> {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            self.pool
                .free
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(connection);
        }
    }
}
impl Query {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.question.trim().is_empty()
                && self.question.len() <= 2000
                && self.project.len() <= 200,
            "invalid query size"
        );
        ensure!([5, 20].contains(&self.depth), "use depth five or twenty");
        if !matches!(self.mode, Mode::Text) {
            validate_vector(&self.embedding)?;
        }
        Ok(())
    }
}

pub struct Evaluation {
    text: Search,
    _candidate: Candidate,
    read_pool: ReadPool,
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
            .map(|_| candidate.db.connect())
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let permits = Semaphore::new(read_connections.len());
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
            read_pool: ReadPool {
                free: Mutex::new(read_connections),
                permits,
            },
            memory,
            token_hash: hash(token.as_bytes()),
            projects,
        })
    }
    pub async fn search(&self, q: Query) -> Result<Value> {
        q.validate()?;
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
                let vector = {
                    let lease = self.read_pool.take().await?;
                    crate::vector_query(
                        lease.connection.as_ref().expect("active read lease"),
                        &q.embedding,
                        &q.project,
                        if matches!(q.mode, Mode::Hybrid) {
                            20
                        } else {
                            q.depth
                        },
                    )
                    .await?
                };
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
            .route_layer(middleware::from_fn_with_state(self.clone(), authorize))
            .layer(DefaultBodyLimit::max(16384))
            .with_state(self)
    }
}
async fn authorize(State(state): State<Arc<Evaluation>>, request: Request, next: Next) -> Response {
    let token = request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if request.headers().contains_key("origin")
        || !token.is_some_and(|t| hash(t.as_bytes()) == state.token_hash)
    {
        return (StatusCode::UNAUTHORIZED, "evaluation token required").into_response();
    }
    next.run(request).await
}
async fn search(
    State(state): State<Arc<Evaluation>>,
    Json(query): Json<Query>,
) -> Result<Json<Value>, (StatusCode, &'static str)> {
    query
        .validate()
        .map_err(|_| (StatusCode::BAD_REQUEST, "invalid evaluation query"))?;
    state.search(query).await.map(Json).map_err(|error| {
        eprintln!("evaluation query failed: {error:#}");
        (StatusCode::INTERNAL_SERVER_ERROR, "evaluation query failed")
    })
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
    async fn read_lease_returns_after_error_and_cancellation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let candidate = Candidate::open(&dir.path().join("lease.db")).await?;
        candidate
            .conn
            .execute("INSERT INTO settings VALUES ('one','1'),('two','2')", ())
            .await?;
        let pool = Arc::new(ReadPool {
            free: Mutex::new(vec![candidate.db.connect()?]),
            permits: Semaphore::new(1),
        });
        {
            let lease = pool.take().await?;
            assert!(
                lease
                    .connection
                    .as_ref()
                    .unwrap()
                    .query("SELECT * FROM absent_table", ())
                    .await
                    .is_err()
            );
        }
        assert_eq!(pool.permits.available_permits(), 1);
        let (sent, received) = tokio::sync::oneshot::channel();
        let copy = pool.clone();
        let job = tokio::spawn(async move {
            let lease = copy.take().await.unwrap();
            let mut rows = lease
                .connection
                .as_ref()
                .unwrap()
                .query("SELECT id FROM settings ORDER BY id", ())
                .await
                .unwrap();
            assert!(rows.next().await.unwrap().is_some());
            sent.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        received.await?;
        job.abort();
        assert!(job.await.unwrap_err().is_cancelled());
        assert_eq!(pool.permits.available_permits(), 1);
        assert_eq!(pool.free.lock().unwrap().len(), 1);
        let lease = pool.take().await?;
        let mut rows = lease
            .connection
            .as_ref()
            .unwrap()
            .query("SELECT COUNT(*) FROM settings", ())
            .await?;
        assert_eq!(rows.next().await?.unwrap().get::<i64>(0)?, 2);
        Ok(())
    }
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
        let state_copy = state.clone();
        let app = state.router();
        let malformed = Request::builder()
            .method("POST")
            .uri("/search")
            .header("content-type", "text/plain")
            .header("origin", "https://outside.example")
            .body(Body::from("not JSON"))?;
        assert_eq!(
            app.clone().oneshot(malformed).await?.status(),
            StatusCode::UNAUTHORIZED
        );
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
        state_copy
            ._candidate
            .conn
            .execute("DROP TABLE documents", ())
            .await?;
        assert_eq!(
            app.oneshot(request("vector", true, false, &vector, ""))
                .await?
                .status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        Ok(())
    }
    #[tokio::test]
    async fn memory_and_turso_agree_on_exact_vectors_and_project_scope() -> Result<()> {
        let graph: Graph = serde_json::from_str(include_str!("../../../examples/demo.json"))?;
        let docs: Vec<_> = graph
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
        let memory = MemorySearch::build(&docs)?;
        let dir = tempfile::tempdir()?;
        let candidate = Candidate::open(&dir.path().join("vectors.db")).await?;
        candidate.upsert(&docs).await?;
        for doc in &docs {
            for depth in [5, 20] {
                for scope in ["", doc.node.evidence.source.as_str()] {
                    assert_eq!(
                        memory.search(&doc.embedding, scope, depth)?,
                        candidate.search(&doc.embedding, scope, depth).await?
                    );
                }
            }
        }
        assert!(memory.search(&docs[0].embedding, "missing", 5)?.is_empty());
        assert!(memory.search(&[0.0; 384], "", 5).is_err());
        Ok(())
    }
}
