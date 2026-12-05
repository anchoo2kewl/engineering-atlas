mod agent;
pub mod auth;
pub mod knowledge;
pub mod model;
pub mod search;
pub mod store;
mod web;

use std::{
    sync::{Arc, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use tokio::sync::Mutex;

use model::Graph;
use search::Search;
use store::Store;

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_secs()
}
pub type Shared = Arc<App>;
pub struct Dataset {
    pub graph: Arc<Graph>,
    pub search: Search,
    pub revision: String,
    pub knowledge: knowledge::Knowledge,
}
pub struct App {
    pub store: Arc<Store>,
    pub dataset: RwLock<Option<Arc<Dataset>>>,
    pub auth: Option<Arc<auth::Auth>>,
    pub update: Mutex<()>,
}

impl App {
    pub fn new(store: Store, auth: Option<Arc<auth::Auth>>) -> Result<Shared> {
        let dataset = if let Some(id) = store.get::<String>("latest")? {
            let graph = store.graph(&id)?;
            let search = Search::build(&graph, id.clone())?
                .into_inner()
                .map_err(|_| anyhow::anyhow!("search lock poisoned"))?;
            let knowledge = knowledge::Knowledge::build(&graph);
            Some(Arc::new(Dataset {
                graph: Arc::new(graph),
                search,
                revision: id,
                knowledge,
            }))
        } else {
            None
        };
        Ok(Arc::new(Self {
            store: Arc::new(store),
            dataset: RwLock::new(dataset),
            auth,
            update: Mutex::new(()),
        }))
    }
}

pub fn router(state: Shared) -> axum::Router {
    web::router(state)
}
