use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use redb::{Database, ReadableDatabase, TableDefinition};
use serde::{Deserialize, Serialize};

use crate::model::{Graph, Scenario};

const RECORDS: TableDefinition<&str, &[u8]> = TableDefinition::new("records");

pub struct Store(pub Database);

#[derive(Serialize, Deserialize, Clone)]
pub struct Revision {
    pub id: String,
    pub title: String,
    pub captured_at: String,
    pub nodes: usize,
    pub edges: usize,
    pub synthetic: bool,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let store = Self(Database::create(path)?);
        #[cfg(unix)]
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        let tx = store.0.begin_write()?;
        tx.open_table(RECORDS)?;
        tx.commit()?;
        Ok(store)
    }

    pub fn get<T: for<'a> Deserialize<'a>>(&self, key: &str) -> Result<Option<T>> {
        let tx = self.0.begin_read()?;
        let table = tx.open_table(RECORDS)?;
        table
            .get(key)?
            .map(|v| serde_json::from_slice(v.value()).context("decode record"))
            .transpose()
    }

    pub fn put<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let bytes = serde_json::to_vec(value)?;
        let tx = self.0.begin_write()?;
        tx.open_table(RECORDS)?.insert(key, bytes.as_slice())?;
        tx.commit()?;
        Ok(())
    }

    pub fn list<T: for<'a> Deserialize<'a>>(&self, prefix: &str) -> Result<Vec<T>> {
        let tx = self.0.begin_read()?;
        let table = tx.open_table(RECORDS)?;
        let mut out = Vec::new();
        for row in table.range(prefix..)? {
            let (key, value) = row?;
            if !key.value().starts_with(prefix) {
                break;
            }
            out.push(serde_json::from_slice(value.value())?);
        }
        Ok(out)
    }

    pub fn import(&self, graph: &Graph) -> Result<String> {
        graph.validate()?;
        let id = graph.digest()?;
        let revision = Revision {
            id: id.clone(),
            title: graph.title.clone(),
            captured_at: graph.captured_at.clone(),
            nodes: graph.nodes.len(),
            edges: graph.edges.len(),
            synthetic: graph.synthetic,
        };
        let mut encoder = zstd::Encoder::new(Vec::new(), 3)?;
        {
            let mut buffer = std::io::BufWriter::with_capacity(65536, &mut encoder);
            serde_json::to_writer(&mut buffer, graph)?;
            buffer.flush()?;
        }
        let compressed = encoder.finish()?;
        let tx = self.0.begin_write()?;
        {
            let mut table = tx.open_table(RECORDS)?;
            for (key, bytes) in [
                (format!("graph:{id}"), compressed),
                (format!("revision:{id}"), serde_json::to_vec(&revision)?),
                ("latest".into(), serde_json::to_vec(&id)?),
            ] {
                table.insert(key.as_str(), bytes.as_slice())?;
            }
        }
        tx.commit()?;
        Ok(id)
    }

    pub fn graph(&self, id: &str) -> Result<Graph> {
        let id = if id == "latest" {
            self.get::<String>("latest")?.context("no graph imported")?
        } else {
            id.to_string()
        };
        let tx = self.0.begin_read()?;
        let table = tx.open_table(RECORDS)?;
        let value = table
            .get(format!("graph:{id}").as_str())?
            .context("revision not found")?;
        let bytes = zstd::stream::decode_all(value.value())?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn activate(&self, id: &str) -> Result<()> {
        self.graph(id)?;
        ensure!(id != "latest", "select a fixed revision");
        self.put("latest", &id)
    }

    pub fn compressed_graph(&self, id: &str) -> Result<Vec<u8>> {
        let tx = self.0.begin_read()?;
        let table = tx.open_table(RECORDS)?;
        let value = table
            .get(format!("graph:{id}").as_str())?
            .context("revision not found")?;
        Ok(value.value().to_vec())
    }

    pub fn backup(&self, destination: &Path) -> Result<()> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let temporary = destination.with_file_name(format!(".atlas-backup-{stamp}.redb"));
        let result = (|| -> Result<()> {
            let backup = Self::open(&temporary)?;
            let read = self.0.begin_read()?;
            let table = read.open_table(RECORDS)?;
            let write = backup.0.begin_write()?;
            {
                let mut target = write.open_table(RECORDS)?;
                for row in table.range::<&str>(..)? {
                    let (key, value) = row?;
                    target.insert(key.value(), value.value())?;
                }
            }
            write.commit()?;
            drop(backup);
            std::fs::rename(&temporary, destination)?;
            #[cfg(unix)]
            std::fs::File::open(
                destination
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new(".")),
            )?
            .sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }

    pub fn scenario(&self, s: &Scenario) -> Result<()> {
        self.put(&format!("scenario:{}", s.id), s)
    }
}
