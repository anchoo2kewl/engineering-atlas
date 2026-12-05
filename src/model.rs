use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub source: String,
    pub revision: String,
    pub locator: String,
    pub digest: String,
    pub analyzer: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Plane {
    Declared,
    Deployed,
    Observed,
    Proposed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    Extracted,
    Inferred,
    Confirmed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub description: String,
    pub plane: Plane,
    pub basis: Basis,
    pub evidence: Evidence,
    #[serde(default)]
    pub properties: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub id: String,
    pub from: String,
    pub to: String,
    pub kind: String,
    pub basis: Basis,
    pub evidence: Evidence,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Gap {
    pub scope: String,
    pub description: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Graph {
    pub schema_version: u32,
    pub title: String,
    pub captured_at: String,
    pub synthetic: bool,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub gaps: Vec<Gap>,
}

impl Graph {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.schema_version == 1, "unsupported schema version");
        ensure!(
            !self.title.is_empty() && self.title.len() <= 200,
            "invalid title"
        );
        ensure!(
            self.nodes.len() <= 500_000 && self.edges.len() <= 2_000_000,
            "graph too large"
        );
        ensure!(
            self.gaps.len() <= 1000
                && self
                    .gaps
                    .iter()
                    .all(|g| g.scope.len() <= 512 && g.description.len() <= 4096),
            "gap records too large"
        );
        let mut ids = HashSet::new();
        for n in &self.nodes {
            ensure!(
                !n.id.is_empty() && n.id.len() <= 512 && ids.insert(&n.id),
                "duplicate or invalid node id"
            );
            ensure!(
                !n.label.is_empty() && n.label.len() <= 1000 && n.description.len() <= 32_000,
                "invalid node text"
            );
            evidence_ok(&n.evidence)?;
        }
        let mut edges = HashSet::new();
        for e in &self.edges {
            ensure!(!e.id.is_empty() && edges.insert(&e.id), "duplicate edge id");
            ensure!(
                ids.contains(&e.from) && ids.contains(&e.to),
                "dangling edge"
            );
            evidence_ok(&e.evidence)?;
        }
        Ok(())
    }

    pub fn digest(&self) -> Result<String> {
        struct Hasher(Sha256);
        impl std::io::Write for Hasher {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.update(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut writer = Hasher(Sha256::new());
        {
            let mut buffer = std::io::BufWriter::with_capacity(65536, &mut writer);
            serde_json::to_writer(&mut buffer, self)?;
            buffer.flush()?;
        }
        Ok(format!("{:x}", writer.0.finalize()))
    }
}

fn evidence_ok(e: &Evidence) -> Result<()> {
    ensure!(
        !e.source.is_empty() && !e.revision.is_empty() && !e.analyzer.is_empty(),
        "evidence requires source, revision, and analyzer"
    );
    ensure!(
        e.digest.len() == 64 && e.digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid evidence hash"
    );
    Ok(())
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub base: String,
    pub title: String,
    pub requirements: String,
    pub targets: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Effect {
    pub node: String,
    pub path: Vec<String>,
    pub reason: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Scenario {
    pub id: String,
    pub proposal: Proposal,
    pub actor: String,
    pub created_at: u64,
    pub effects: Vec<Effect>,
    pub truncated: bool,
    pub status: String,
}

pub fn analyze(graph: &Graph, proposal: Proposal, actor: String, now: u64) -> Result<Scenario> {
    ensure!(
        !proposal.title.trim().is_empty() && proposal.title.len() <= 200,
        "invalid scenario title"
    );
    ensure!(
        proposal.requirements.len() <= 16_000,
        "requirements too long"
    );
    ensure!(
        !proposal.targets.is_empty() && proposal.targets.len() <= 50,
        "select 1 to 50 targets"
    );
    let nodes: HashSet<_> = graph.nodes.iter().map(|n| &n.id).collect();
    ensure!(
        proposal.targets.iter().all(|id| nodes.contains(id)),
        "unknown scenario target"
    );
    let mut dependencies: HashMap<&str, Vec<(&str, &Edge, &str)>> = HashMap::new();
    for e in &graph.edges {
        // A dependent points to its dependency. Containment does not imply impact.
        if matches!(
            e.kind.as_str(),
            "depends_on" | "calls" | "reads" | "deployed_on" | "tests" | "consumes"
        ) {
            dependencies
                .entry(&e.to)
                .or_default()
                .push((&e.from, e, "dependent"));
        }
        if matches!(e.kind.as_str(), "writes" | "implements" | "publishes") {
            dependencies
                .entry(&e.from)
                .or_default()
                .push((&e.to, e, "output"));
        }
    }
    let mut seen: HashSet<String> = proposal.targets.iter().cloned().collect();
    let mut queue: VecDeque<_> = proposal
        .targets
        .iter()
        .map(|id| (id.clone(), Vec::<String>::new()))
        .collect();
    let mut effects = Vec::new();
    let mut truncated = false;
    while let Some((current, path)) = queue.pop_front() {
        if let Some(next) = dependencies.get(current.as_str()) {
            for (id, edge, reason) in next {
                if seen.contains(*id) {
                    continue;
                }
                if path.len() >= 8 || effects.len() >= 5000 {
                    truncated = true;
                    continue;
                }
                seen.insert(id.to_string());
                let mut route = path.clone();
                route.push(edge.id.clone());
                effects.push(Effect {
                    node: id.to_string(),
                    path: route.clone(),
                    reason: format!("{reason}: {}", edge.kind),
                });
                queue.push_back((id.to_string(), route));
            }
        }
    }
    let id = hash(&serde_json::to_vec(&(&proposal, &actor, now))?);
    Ok(Scenario {
        id,
        proposal,
        actor,
        created_at: now,
        effects,
        truncated,
        status: "predicted; no experiment executed".into(),
    })
}
