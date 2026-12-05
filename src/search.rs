use std::sync::RwLock;

use anyhow::Result;
use tantivy::{
    Index, IndexReader, TantivyDocument, Term,
    collector::TopDocs,
    doc,
    query::{BooleanQuery, Occur, QueryParser, TermQuery},
    schema::{IndexRecordOption, STORED, STRING, Schema, TEXT, Value},
};

use crate::model::Graph;

pub struct Search {
    pub index: Index,
    reader: IndexReader,
    pub revision: String,
}

impl Search {
    pub fn build(graph: &Graph, revision: String) -> Result<RwLock<Self>> {
        let mut schema = Schema::builder();
        let id = schema.add_text_field("id", STRING | STORED);
        let text = schema.add_text_field("text", TEXT);
        let project = schema.add_text_field("project", STRING);
        let kind = schema.add_text_field("kind", STRING);
        let index = Index::create_in_ram(schema.build());
        let mut writer = index.writer_with_num_threads(1, 32_000_000)?;
        for n in &graph.nodes {
            writer.add_document(doc!(id => n.id.as_str(), project => n.evidence.source.as_str(), kind => n.kind.as_str(), text => format!("{} {} {} {}", n.label, n.kind, n.description, n.evidence.locator)))?;
        }
        writer.commit()?;
        let reader = index.reader()?;
        Ok(RwLock::new(Self {
            index,
            reader,
            revision,
        }))
    }

    pub fn query(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        self.query_in_project(query, "", limit)
    }

    pub fn query_in_project(
        &self,
        query: &str,
        project: &str,
        limit: usize,
    ) -> Result<Vec<String>> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let schema = self.index.schema();
        let text = schema.get_field("text")?;
        let id = schema.get_field("id")?;
        let parser = QueryParser::for_index(&self.index, vec![text]);
        let (q, _) = parser.parse_query_lenient(query);
        let mut clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> = vec![
            (Occur::Must, q),
            (
                Occur::Should,
                Box::new(TermQuery::new(
                    Term::from_field_text(schema.get_field("kind")?, "guide"),
                    IndexRecordOption::Basic,
                )),
            ),
        ];
        if !project.is_empty() {
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(schema.get_field("project")?, project),
                    IndexRecordOption::Basic,
                )),
            ));
        }
        let q = BooleanQuery::new(clauses);
        let searcher = self.reader.searcher();
        let mut ids = Vec::new();
        for (score, address) in searcher.search(&q, &TopDocs::with_limit(limit.clamp(1, 100)))? {
            let doc: TantivyDocument = searcher.doc(address)?;
            if let Some(v) = doc.get_first(id).and_then(|v| v.as_str()) {
                ids.push((score, v.to_string()));
            }
        }
        ids.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        Ok(ids.into_iter().map(|(_, id)| id).collect())
    }
}
