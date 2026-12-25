//! Nodes and edges for the graph view, such as an event chain or a technology tree.

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Map, Value};
use tower_lsp::jsonrpc::{Error, ErrorCode, Result};

use cwtools_info::SourceLocation;

use crate::Backend;
use crate::navigation::REQUEST_FAILED;

pub(crate) const MAX_GRAPH_NODES: usize = 500;

const MAX_GRAPH_EDGES: usize = MAX_GRAPH_NODES * 8;
const MAX_GRAPH_USE_SITES_PER_NODE: usize = 64;

const MAX_LABEL_CHARS: usize = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GraphLocation {
    pub(crate) filename: String,
    pub(crate) line: u32,
    pub(crate) column: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GraphReference {
    pub(crate) key: String,
    pub(crate) is_outgoing: bool,
    pub(crate) label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GraphNodeDetail {
    pub(crate) key: String,
    pub(crate) values: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GraphNode {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) references: Vec<GraphReference>,
    pub(crate) location: Option<GraphLocation>,
    pub(crate) details: Vec<GraphNodeDetail>,
    pub(crate) is_primary: bool,
    pub(crate) entity_type: String,
    pub(crate) entity_type_display_name: Option<String>,
    pub(crate) abbreviation: Option<String>,
}

impl GraphLocation {
    fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("filename".to_string(), Value::from(self.filename.clone()));
        o.insert("line".to_string(), Value::from(self.line));
        o.insert("column".to_string(), Value::from(self.column));
        Value::Object(o)
    }
}

impl GraphReference {
    fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("key".to_string(), Value::from(self.key.clone()));
        o.insert("isOutgoing".to_string(), Value::from(self.is_outgoing));
        if let Some(label) = &self.label {
            o.insert("label".to_string(), Value::from(label.clone()));
        }
        Value::Object(o)
    }
}

impl GraphNodeDetail {
    fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("key".to_string(), Value::from(self.key.clone()));
        o.insert(
            "values".to_string(),
            Value::Array(self.values.iter().cloned().map(Value::from).collect()),
        );
        Value::Object(o)
    }
}

impl GraphNode {
    pub(crate) fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("id".to_string(), Value::from(self.id.clone()));
        if let Some(name) = &self.name {
            o.insert("name".to_string(), Value::from(name.clone()));
        }
        o.insert(
            "references".to_string(),
            Value::Array(
                self.references
                    .iter()
                    .map(GraphReference::to_json)
                    .collect(),
            ),
        );
        if let Some(loc) = &self.location {
            o.insert("location".to_string(), loc.to_json());
        }
        if !self.details.is_empty() {
            o.insert(
                "details".to_string(),
                Value::Array(self.details.iter().map(GraphNodeDetail::to_json).collect()),
            );
        }
        o.insert("isPrimary".to_string(), Value::from(self.is_primary));
        o.insert(
            "entityType".to_string(),
            Value::from(self.entity_type.clone()),
        );
        if let Some(display) = &self.entity_type_display_name {
            o.insert(
                "entityTypeDisplayName".to_string(),
                Value::from(display.clone()),
            );
        }
        if let Some(abbrev) = &self.abbreviation {
            o.insert("abbreviation".to_string(), Value::from(abbrev.clone()));
        }
        Value::Object(o)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct GraphEntity {
    pub(crate) type_name: String,
    pub(crate) name: String,
    pub(crate) file_uri: String,
    pub(crate) location: SourceLocation,
}

trait GraphSource {
    fn unrooted_seeds(
        &self,
        type_name: &str,
        builder: &mut GraphBuilder,
        budget: usize,
    ) -> (usize, Vec<GraphEntity>);
    #[cfg(test)]
    fn instances(&self, type_name: &str) -> Vec<GraphEntity>;
    /// Instances of `type_name` named `name`, ignoring ASCII case, filtered before any copy.
    fn instances_named(&self, type_name: &str, name: &str) -> Vec<GraphEntity>;
    fn use_sites(&self, type_name: &str, name: &str, limit: usize) -> GraphUseSites;
    fn instances_in_file(&self, file_uri: &str) -> Vec<GraphEntity>;
}

#[derive(Debug, Clone, Default)]
pub(crate) struct GraphUseSites {
    pub(crate) sites: Vec<(String, SourceLocation)>,
    pub(crate) omitted: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct GraphRequest {
    pub(crate) entity_type: String,
    pub(crate) root_instance: Option<String>,
    pub(crate) depth: u32,
    pub(crate) related_types: Vec<String>,
    pub(crate) max_nodes: usize,
    pub(crate) max_edges: usize,
    pub(crate) max_use_sites_per_node: usize,
    pub(crate) workspace_prefix: Option<Arc<str>>,
}

#[derive(Debug, Clone)]
pub(crate) struct GraphBuild {
    pub(crate) nodes: Vec<GraphNode>,
    pub(crate) seed_total: usize,
    pub(crate) omitted: usize,
    pub(crate) cap: usize,
    pub(crate) omitted_use_sites: usize,
    pub(crate) use_site_cap: usize,
    pub(crate) edge_cap_reached: bool,
    pub(crate) edge_cap: usize,
}

impl GraphBuild {
    pub(crate) fn truncated(&self) -> bool {
        self.omitted > 0 || self.omitted_use_sites > 0 || self.edge_cap_reached
    }

    pub(crate) fn add_truncation_notice(&mut self, entity_type: &str) {
        if !self.truncated() {
            return;
        }
        let mut values = Vec::new();
        if self.omitted > 0 {
            values.push(format!(
                "showing {} of {} nodes (cap {}); {} {entity_type} instance(s) matched",
                self.nodes.len(),
                self.nodes.len() + self.omitted,
                self.cap,
                self.seed_total,
            ));
        }
        if self.omitted_use_sites > 0 {
            values.push(format!(
                "omitted {} use site(s) after applying the per-node cap of {}",
                self.omitted_use_sites, self.use_site_cap,
            ));
        }
        if self.edge_cap_reached {
            values.push(format!(
                "edge cap of {} reached; connections beyond it were not included",
                self.edge_cap,
            ));
        }
        let detail = GraphNodeDetail {
            key: "truncated".to_string(),
            values,
        };
        for node in &mut self.nodes {
            node.details.push(detail.clone());
        }
    }
}

enum Slot {
    New(usize),
    Existing,
    Full,
}

#[derive(Debug, PartialEq, Eq)]
enum EdgeResult {
    Added,
    Ignored,
    Full,
}

struct GraphBuilder {
    nodes: Vec<GraphNode>,
    entities: Vec<GraphEntity>,
    by_id: HashMap<String, usize>,
    edges: HashSet<(usize, usize)>,
    dropped: HashSet<String>,
    edge_cap: usize,
    edge_cap_reached: bool,
}

impl GraphBuilder {
    fn new(edge_cap: usize) -> Self {
        Self {
            nodes: Vec::new(),
            entities: Vec::new(),
            by_id: HashMap::new(),
            edges: HashSet::new(),
            dropped: HashSet::new(),
            edge_cap,
            edge_cap_reached: false,
        }
    }

    // Only winners need locations. Keep every omitted ID for the walk's truncation count.
    fn select_seeds<'a>(
        &mut self,
        type_name: &str,
        instances: impl Iterator<Item = (&'a str, &'a str, SourceLocation)>,
        budget: usize,
    ) -> (usize, Vec<GraphEntity>) {
        let remaining = budget - self.nodes.len();
        let mut total = 0;
        let mut ordered = BTreeMap::new();
        let mut selected = HashMap::new();
        for (file, name, location) in instances {
            total += 1;
            let id = name.to_ascii_lowercase();
            if self.by_id.contains_key(&id) {
                continue;
            }
            let key = (file, location.line, location.col, name);
            if let Some(previous) = selected.get(&id) {
                if *previous <= key {
                    continue;
                }
                ordered.remove(previous);
            } else if ordered.len() == remaining {
                let Some(last) = ordered.last_entry().filter(|entry| key < *entry.key()) else {
                    self.dropped.insert(id);
                    continue;
                };
                let evicted = last.key().3.to_ascii_lowercase();
                selected.remove(&evicted);
                self.dropped.insert(evicted);
                last.remove();
            }
            // An earlier spelling of an omitted ID can still win a slot.
            self.dropped.remove(&id);
            selected.insert(id, key);
            ordered.insert(key, location);
        }
        let seeds = ordered
            .into_iter()
            .map(|((file, _, _, name), location)| GraphEntity {
                type_name: type_name.to_string(),
                name: name.to_string(),
                file_uri: file.to_string(),
                location,
            })
            .collect();
        (total, seeds)
    }

    fn push(&mut self, entity: GraphEntity, req: &GraphRequest, limit: usize) -> Slot {
        let key = entity.name.to_ascii_lowercase();
        if self.by_id.contains_key(&key) {
            return Slot::Existing;
        }
        if self.nodes.len() >= limit {
            self.dropped.insert(key);
            return Slot::Full;
        }
        Slot::New(self.insert(key, entity, req))
    }

    /// Add `entity` as a new node under its lowercased `key`, which the caller
    /// has checked is not already a node and fits the node budget.
    fn insert(&mut self, key: String, entity: GraphEntity, req: &GraphRequest) -> usize {
        let idx = self.nodes.len();
        self.by_id.insert(key, idx);
        self.nodes.push(GraphNode {
            id: entity.name.clone(),
            name: None,
            references: Vec::new(),
            location: Some(GraphLocation {
                filename: uri_to_display_path(&entity.file_uri),
                line: entity.location.line,
                column: u32::from(entity.location.col) + 1,
            }),
            details: vec![GraphNodeDetail {
                key: "file".to_string(),
                values: vec![crate::paths::logical_path_from_uri(
                    &entity.file_uri,
                    &req.workspace_prefix,
                )],
            }],
            is_primary: entity.type_name.eq_ignore_ascii_case(&req.entity_type),
            entity_type: entity.type_name.clone(),
            entity_type_display_name: Some(humanize_type_name(&entity.type_name)),
            abbreviation: Some(abbreviate_type_name(&entity.type_name)),
        });
        self.entities.push(entity);
        idx
    }

    fn has_edge_capacity(&self) -> bool {
        self.edges.len() < self.edge_cap
    }

    fn edge_would_add(&self, from: usize, to: usize) -> bool {
        from != to && !self.edges.contains(&(from, to))
    }

    fn add_edge(&mut self, from: usize, to: usize) -> EdgeResult {
        if !self.edge_would_add(from, to) {
            return EdgeResult::Ignored;
        }
        if !self.has_edge_capacity() {
            self.edge_cap_reached = true;
            return EdgeResult::Full;
        }
        self.edges.insert((from, to));
        let label = (self.entities[from].type_name != self.entities[to].type_name)
            .then(|| self.entities[to].type_name.clone());
        let key = self.nodes[to].id.clone();
        self.nodes[from].references.push(GraphReference {
            key,
            is_outgoing: true,
            label,
        });
        EdgeResult::Added
    }
}

fn contains_site(entity: &GraphEntity, site: SourceLocation) -> bool {
    let start = (entity.location.line, entity.location.col);
    let at = (site.line, site.col);
    start <= at && at <= entity.location.end
}

fn is_whole_file(entity: &GraphEntity) -> bool {
    entity.location.line == 1 && entity.location.col == 0 && entity.location.end == (1, 0)
}

/// Segment tree preserving the latest-start containing owner choice.
struct OwnerIndex {
    owners: Vec<GraphEntity>,
    max_ends: Vec<Option<(u32, u16)>>,
    leaf_count: usize,
    whole_file_owner: Option<usize>,
}

impl OwnerIndex {
    fn new(owners: Vec<GraphEntity>) -> Self {
        let whole_file_order = owners.iter().position(is_whole_file);
        let mut ordered: Vec<(usize, GraphEntity)> = owners.into_iter().enumerate().collect();
        ordered.sort_by_key(|(order, entity)| (entity.location.line, entity.location.col, *order));
        let whole_file_owner = whole_file_order
            .and_then(|order| ordered.iter().position(|(original, _)| *original == order));
        let owners: Vec<GraphEntity> = ordered.into_iter().map(|(_, entity)| entity).collect();
        let leaf_count = owners.len().next_power_of_two();
        let mut max_ends = vec![None; leaf_count * 2];
        for (idx, owner) in owners.iter().enumerate() {
            max_ends[leaf_count + idx] = Some(owner.location.end);
        }
        for idx in (1..leaf_count).rev() {
            max_ends[idx] = match (max_ends[idx * 2], max_ends[idx * 2 + 1]) {
                (Some(left), Some(right)) => Some(left.max(right)),
                (left, right) => left.or(right),
            };
        }
        Self {
            owners,
            max_ends,
            leaf_count,
            whole_file_owner,
        }
    }

    fn innermost_owner(&self, site: SourceLocation) -> Option<&GraphEntity> {
        let at = (site.line, site.col);
        let before_site = self
            .owners
            .partition_point(|owner| (owner.location.line, owner.location.col) <= at);
        self.rightmost_containing(1, 0, self.leaf_count, before_site, site)
            .map(|idx| &self.owners[idx])
            .or_else(|| self.whole_file_owner.map(|idx| &self.owners[idx]))
    }

    fn rightmost_containing(
        &self,
        node: usize,
        start: usize,
        end: usize,
        before_site: usize,
        site: SourceLocation,
    ) -> Option<usize> {
        let at = (site.line, site.col);
        if start >= before_site || self.max_ends[node].is_none_or(|max_end| max_end < at) {
            return None;
        }
        if end - start == 1 {
            return contains_site(&self.owners[start], site).then_some(start);
        }
        let middle = start + (end - start) / 2;
        self.rightmost_containing(node * 2 + 1, middle, end, before_site, site)
            .or_else(|| self.rightmost_containing(node * 2, start, middle, before_site, site))
    }
}

fn build_graph<S: GraphSource + ?Sized>(src: &S, req: &GraphRequest) -> GraphBuild {
    let mut builder = GraphBuilder::new(req.max_edges);
    let mut queue: VecDeque<(usize, u32)> = VecDeque::new();
    let mut seed_total = 0;
    let mut omitted_use_sites = 0;
    let seed_budget = req.max_nodes.div_ceil(2).max(1);

    let mut seed_types = vec![req.entity_type.clone()];
    if req.root_instance.is_none() {
        seed_types.extend(
            req.related_types
                .iter()
                .filter(|t| !t.eq_ignore_ascii_case(&req.entity_type))
                .cloned(),
        );
    }

    for type_name in &seed_types {
        let (total, instances) = if let Some(root) = &req.root_instance {
            let seed = rooted_seed(src, type_name, root);
            (usize::from(seed.is_some()), seed.into_iter().collect())
        } else {
            src.unrooted_seeds(type_name, &mut builder, seed_budget)
        };
        seed_total += total;
        for entity in instances {
            if let Slot::New(idx) = builder.push(entity, req, seed_budget) {
                queue.push_back((idx, 0));
            }
        }
    }

    let mut file_cache: HashMap<String, OwnerIndex> = HashMap::new();
    'walk: while let Some((idx, level)) = queue.pop_front() {
        if level >= req.depth {
            continue;
        }
        let (type_name, name) = {
            let e = &builder.entities[idx];
            (e.type_name.clone(), e.name.clone())
        };
        let use_sites = src.use_sites(&type_name, &name, req.max_use_sites_per_node);
        omitted_use_sites += use_sites.omitted;
        for (file_uri, site) in use_sites.sites {
            let owners = file_cache
                .entry(file_uri.clone())
                .or_insert_with(|| OwnerIndex::new(src.instances_in_file(&file_uri)));
            let Some(owner) = owners.innermost_owner(site) else {
                continue;
            };
            if !type_allowed(req, &owner.type_name) {
                continue;
            }
            // Borrowed from the file's owner index until it becomes a new node.
            let key = owner.name.to_ascii_lowercase();
            if let Some(&owner_idx) = builder.by_id.get(&key) {
                if builder.add_edge(owner_idx, idx) == EdgeResult::Full {
                    break 'walk;
                }
                continue;
            }
            if !builder.has_edge_capacity() {
                builder.edge_cap_reached = true;
                break 'walk;
            }
            if builder.nodes.len() >= req.max_nodes {
                builder.dropped.insert(key);
                continue;
            }
            let owner_idx = builder.insert(key, owner.clone(), req);
            match builder.add_edge(owner_idx, idx) {
                EdgeResult::Added => queue.push_back((owner_idx, level + 1)),
                EdgeResult::Ignored => {}
                EdgeResult::Full => break 'walk,
            }
        }
    }

    GraphBuild {
        nodes: builder.nodes,
        seed_total,
        omitted: builder.dropped.len(),
        cap: req.max_nodes,
        omitted_use_sites,
        use_site_cap: req.max_use_sites_per_node,
        edge_cap_reached: builder.edge_cap_reached,
        edge_cap: req.max_edges,
    }
}

fn seed_order(a: &GraphEntity, b: &GraphEntity) -> CmpOrdering {
    (&a.file_uri, a.location.line, a.location.col, &a.name).cmp(&(
        &b.file_uri,
        b.location.line,
        b.location.col,
        &b.name,
    ))
}

/// The first match in `seed_order`, ties in source order, as sort-then-find picked.
fn rooted_seed<S: GraphSource + ?Sized>(
    src: &S,
    type_name: &str,
    root: &str,
) -> Option<GraphEntity> {
    src.instances_named(type_name, root)
        .into_iter()
        .min_by(seed_order)
}

fn type_allowed(req: &GraphRequest, type_name: &str) -> bool {
    req.related_types.is_empty()
        || type_name.eq_ignore_ascii_case(&req.entity_type)
        || req
            .related_types
            .iter()
            .any(|t| t.eq_ignore_ascii_case(type_name))
}

fn uri_to_display_path(uri: &str) -> String {
    crate::paths::uri_to_path_str(uri).replace('\\', "/")
}

fn humanize_type_name(type_name: &str) -> String {
    let mut out = String::with_capacity(type_name.len());
    for word in type_name.split(['_', '.']).filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    if out.is_empty() {
        type_name.to_string()
    } else {
        out
    }
}

fn abbreviate_type_name(type_name: &str) -> String {
    let abbrev: String = type_name
        .split(['_', '.'])
        .filter_map(|w| w.chars().next())
        .flat_map(char::to_uppercase)
        .collect();
    if abbrev.is_empty() {
        type_name.to_uppercase()
    } else {
        abbrev
    }
}

fn truncate_label(label: &str) -> String {
    if label.chars().count() <= MAX_LABEL_CHARS {
        return label.to_string();
    }
    let mut s: String = label.chars().take(MAX_LABEL_CHARS).collect();
    s.push('…');
    s
}

fn graph_not_ready(message: impl Into<String>) -> Error {
    Error {
        code: ErrorCode::ServerError(REQUEST_FAILED),
        message: message.into().into(),
        data: None,
    }
}

struct BackendGraphSource<'a> {
    backend: &'a Backend,
    open: crate::navigation::PreparedOpenSites<'a>,
}

#[cfg(test)]
thread_local! {
    static AFTER_FIRST_LOOKUP: std::cell::Cell<Option<fn(&Backend)>> = const { std::cell::Cell::new(None) };
}

impl GraphSource for BackendGraphSource<'_> {
    fn unrooted_seeds(
        &self,
        type_name: &str,
        builder: &mut GraphBuilder,
        budget: usize,
    ) -> (usize, Vec<GraphEntity>) {
        let index = Arc::clone(&self.backend.state.info_service.read().type_index);
        builder.select_seeds(
            type_name,
            index
                .instances(type_name)
                .iter()
                .map(|(file, inst)| (file.as_ref(), inst.name.as_str(), inst.location)),
            budget,
        )
    }

    #[cfg(test)]
    fn instances(&self, type_name: &str) -> Vec<GraphEntity> {
        let info = self.backend.state.info_service.read();
        info.type_index
            .instances(type_name)
            .iter()
            .map(|(file_uri, inst)| GraphEntity {
                type_name: type_name.to_string(),
                name: inst.name.clone(),
                file_uri: file_uri.to_string(),
                location: inst.location,
            })
            .collect()
    }

    fn instances_named(&self, type_name: &str, name: &str) -> Vec<GraphEntity> {
        let info = self.backend.state.info_service.read();
        info.type_index
            .instances(type_name)
            .iter()
            .filter(|(_, inst)| inst.name.eq_ignore_ascii_case(name))
            .map(|(file_uri, inst)| GraphEntity {
                type_name: type_name.to_string(),
                name: inst.name.clone(),
                file_uri: file_uri.to_string(),
                location: inst.location,
            })
            .collect()
    }

    fn use_sites(&self, type_name: &str, name: &str, limit: usize) -> GraphUseSites {
        let (sites, omitted) = self
            .backend
            .collect_use_sites_bounded(&self.open, type_name, name, limit);
        #[cfg(test)]
        if let Some(edit) = AFTER_FIRST_LOOKUP.take() {
            edit(self.backend);
        }
        GraphUseSites {
            sites: sites
                .into_iter()
                .map(|site| (site.file.to_string(), site.key))
                .collect(),
            omitted,
        }
    }

    fn instances_in_file(&self, file_uri: &str) -> Vec<GraphEntity> {
        let info = self.backend.state.info_service.read();
        info.type_index
            .instances_in_file(file_uri)
            .into_iter()
            .map(|(type_name, inst)| GraphEntity {
                type_name: type_name.to_string(),
                name: inst.name.clone(),
                file_uri: file_uri.to_string(),
                location: inst.location,
            })
            .collect()
    }
}

/// Flat, use-site-free source of one type, for `benches/` to time seeding alone.
#[doc(hidden)]
pub struct BenchGraph {
    type_name: String,
    entities: Vec<GraphEntity>,
}

impl BenchGraph {
    /// `instances` are `(name, file_uri, line, col)`, kept in the order given.
    pub fn new(
        type_name: &str,
        instances: impl IntoIterator<Item = (String, String, u32, u16)>,
    ) -> Self {
        let entities = instances
            .into_iter()
            .map(|(name, file_uri, line, col)| GraphEntity {
                type_name: type_name.to_string(),
                name,
                file_uri,
                location: SourceLocation {
                    line,
                    col,
                    end: (line, col),
                },
            })
            .collect();
        Self {
            type_name: type_name.to_string(),
            entities,
        }
    }

    /// Build the graph, rooted at `root` if given; returns `(nodes, seed total)`.
    pub fn build(&self, root: Option<&str>) -> (usize, usize) {
        let req = GraphRequest {
            entity_type: self.type_name.clone(),
            root_instance: root.map(str::to_string),
            depth: 1,
            related_types: Vec::new(),
            max_nodes: MAX_GRAPH_NODES,
            max_edges: MAX_GRAPH_EDGES,
            max_use_sites_per_node: MAX_GRAPH_USE_SITES_PER_NODE,
            workspace_prefix: None,
        };
        let build = build_graph(self, &req);
        (build.nodes.len(), build.seed_total)
    }
}

impl GraphSource for BenchGraph {
    fn unrooted_seeds(
        &self,
        type_name: &str,
        builder: &mut GraphBuilder,
        budget: usize,
    ) -> (usize, Vec<GraphEntity>) {
        builder.select_seeds(
            type_name,
            self.entities
                .iter()
                .filter(|e| e.type_name == type_name)
                .map(|e| (e.file_uri.as_str(), e.name.as_str(), e.location)),
            budget,
        )
    }

    #[cfg(test)]
    fn instances(&self, type_name: &str) -> Vec<GraphEntity> {
        if type_name != self.type_name {
            return Vec::new();
        }
        self.entities.clone()
    }

    fn instances_named(&self, type_name: &str, name: &str) -> Vec<GraphEntity> {
        if type_name != self.type_name {
            return Vec::new();
        }
        self.entities
            .iter()
            .filter(|entity| entity.name.eq_ignore_ascii_case(name))
            .cloned()
            .collect()
    }

    fn use_sites(&self, _type_name: &str, _name: &str, _limit: usize) -> GraphUseSites {
        GraphUseSites::default()
    }

    fn instances_in_file(&self, file_uri: &str) -> Vec<GraphEntity> {
        self.entities
            .iter()
            .filter(|entity| entity.file_uri == file_uri)
            .cloned()
            .collect()
    }
}

/// A rooted `getGraphData` request over unsaved edits, with parsing and indexing
/// outside the timed loop. The index points every caller at f_0; only the open
/// buffers form a chain, alternating value references and alias keys.
#[doc(hidden)]
pub struct BenchGraphRequest {
    backend: Backend,
    arguments: [Value; 3],
}

impl BenchGraphRequest {
    pub fn open_chain(buffers: usize) -> Self {
        use cwtools_parser::parser::parse_string;

        let state = Arc::new(crate::DocumentState::new());
        let table = &state.string_table;
        let schema = r#"
            types = { type[focus] = { path = "game/common/national_focus" name_field = id } }
            focus = { id = scalar base = <focus> }
            alias[effect:unlock_<focus>] = yes
        "#;
        let rules =
            cwtools_rules::rules_converter::ast_to_ruleset(&parse_string(schema, table), table);
        state.config.write().workspace_prefix =
            Some(crate::paths::workspace_prefix_of("file:///mod"));
        for i in 0..buffers {
            let path = format!("common/national_focus/{i}.txt");
            let uri = format!("file:///mod/{path}");
            let indexed = format!("focus = {{ id = f_{i} base = f_0 }}");
            state.info_service.write().index_file_with_path(
                &uri,
                &parse_string(&indexed, table),
                table,
                &rules,
                &path,
            );
            let link = match i {
                0 => String::new(),
                _ if i.is_multiple_of(2) => format!("unlock_f_{} = yes", i - 1),
                _ => format!("base = f_{}", i - 1),
            };
            let text = format!("focus = {{ id = f_{i} {link} }}");
            let hash = cwtools_cache::workspace::content_hash(&text);
            let doc = crate::state::ParsedDoc {
                version: 1,
                ast: Some(Arc::new(parse_string(&text, table))),
                ast_version: Some(1),
                ast_source_bytes: text.len(),
                text: text.into(),
                loc_cache: None,
            };
            state
                .documents
                .lock()
                .open_with_hash(uri, doc, hash)
                .expect("open graph fixture within server limits");
        }
        state.rules.write().ruleset = Some(Arc::new(rules));
        state.index_ready.store(true, Ordering::Relaxed);
        let (service, _) = tower_lsp::LspService::new(|client| Backend { client, state });
        Self {
            backend: service.inner().clone(),
            arguments: ["focus".into(), buffers.into(), "f_0".into()],
        }
    }

    pub async fn run(&self) -> Value {
        self.backend
            .get_graph_data(&self.arguments)
            .await
            .expect("valid graph request")
            .expect("graph response")
    }
}

impl Backend {
    pub(crate) async fn get_graph_entity_at_position(
        &self,
        arguments: &[Value],
    ) -> Result<Option<Value>> {
        let file_uri = arguments
            .first()
            .and_then(Value::as_str)
            .filter(|uri| !uri.is_empty())
            .ok_or_else(|| {
                Error::invalid_params("getGraphEntityAtPosition: missing document URI")
            })?;
        let canonical_file_uri = crate::paths::canonical_uri(file_uri);
        let line = arguments
            .get(1)
            .and_then(Value::as_u64)
            .and_then(|line| u32::try_from(line).ok())
            .ok_or_else(|| {
                Error::invalid_params(
                    "getGraphEntityAtPosition: line must be a non-negative integer",
                )
            })?;
        let column = arguments
            .get(2)
            .and_then(Value::as_u64)
            .and_then(|column| u32::try_from(column).ok())
            .ok_or_else(|| {
                Error::invalid_params(
                    "getGraphEntityAtPosition: character must be a non-negative integer",
                )
            })?;
        let lsp_position = tower_lsp::lsp_types::Position::new(line, column);
        let position = crate::paths::lsp_pos_to_source(lsp_position);
        let (source_line, source_column) = if let Some(text) =
            self.file_text_for(&canonical_file_uri).await
        {
            crate::paths::lsp_pos_to_source_in_text(&text, lsp_position, &self.position_encoding())
        } else {
            position
        };
        let cursor = (source_line, source_column);
        let entity = {
            let info = self.state.info_service.read();
            let instances = info.type_index.instances_in_file(&canonical_file_uri);
            instances
                .iter()
                .filter(|(_, instance)| {
                    !(instance.location.line == 1
                        && instance.location.col == 0
                        && instance.location.end == (1, 0))
                        && (instance.location.line, instance.location.col) <= cursor
                        && cursor <= instance.location.end
                })
                .min_by(|left, right| innermost_first(left, right))
                .or_else(|| {
                    instances
                        .iter()
                        .filter(|(_, instance)| {
                            instance.location.line == 1
                                && instance.location.col == 0
                                && instance.location.end == (1, 0)
                        })
                        .min_by_key(|(type_name, instance)| (*type_name, &instance.name))
                })
                .map(|(type_name, instance)| (type_name.to_string(), instance.name.clone()))
        };
        let Some((entity_type, name)) = entity else {
            return Ok(Some(Value::Null));
        };
        Ok(Some(
            serde_json::json!({ "entityType": entity_type, "name": name }),
        ))
    }

    pub(crate) async fn get_graph_data(&self, arguments: &[Value]) -> Result<Option<Value>> {
        let requested_type = arguments
            .first()
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                Error::invalid_params(
                    "getGraphData: first argument must be a non-empty entity type name",
                )
            })?
            .to_string();
        let depth = arguments
            .get(1)
            .ok_or_else(|| Error::invalid_params("getGraphData: missing depth argument"))?;
        // A whole float (`3.0`) is a legitimate JSON encoding of an integer.
        let depth = depth
            .as_i64()
            .or_else(|| {
                depth
                    .as_f64()
                    .filter(|f| f.fract() == 0.0)
                    .map(|f| f as i64)
            })
            .ok_or_else(|| {
                Error::invalid_params(format!(
                    "getGraphData: depth must be an integer, got {depth}"
                ))
            })?;
        if depth < 1 {
            return Err(Error::invalid_params(format!(
                "getGraphData: depth must be at least 1, got {depth}"
            )));
        }
        let root_instance = match arguments.get(2) {
            None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
                    .ok_or_else(|| {
                        Error::invalid_params(
                            "getGraphData: root instance must be a non-empty string",
                        )
                    })?,
            ),
        };

        if !self.state.index_ready.load(Ordering::Relaxed) {
            return Err(graph_not_ready(
                "getGraphData: the workspace index is still building; try again once the initial scan finishes",
            ));
        }

        let ruleset = self.state.rules.read().ruleset.clone().ok_or_else(|| {
            graph_not_ready("getGraphData: no rules config is loaded, so no entity types are known")
        })?;
        let rule = ruleset
            .type_by_name()
            .get(&requested_type)
            .map(|&i| &ruleset.types[i])
            .or_else(|| {
                ruleset
                    .types
                    .iter()
                    .find(|t| t.name.eq_ignore_ascii_case(&requested_type))
            });
        // File replacement uses Arc::make_mut. A weak handle detects it without
        // making a concurrent edit copy the entire index. Alias reclassification
        // can separately drain pending names after the file write lock drops.
        let (entity_type, index, aliases_pending) = {
            let info = self.state.info_service.read();
            if info.type_index.map().values().all(Vec::is_empty) {
                return Err(graph_not_ready(
                    "getGraphData: the workspace index is empty; no entities have been indexed",
                ));
            }
            let resolved = rule.map(|t| t.name.clone()).or_else(|| {
                info.type_index
                    .map()
                    .keys()
                    .find(|k| k.eq_ignore_ascii_case(&requested_type))
                    .cloned()
            });
            (
                resolved,
                Arc::downgrade(&info.type_index),
                info.type_index.has_instance_name_changes(),
            )
        };
        let entity_type = entity_type.ok_or_else(|| {
            Error::invalid_params(format!(
                "getGraphData: unknown entity type '{requested_type}' \
                 (not defined by the loaded rules and not present in the workspace index)"
            ))
        })?;

        let req = GraphRequest {
            entity_type,
            root_instance,
            depth: u32::try_from(depth).unwrap_or(u32::MAX),
            related_types: rule.map_or_else(Vec::new, |t| t.graph_related_types.clone()),
            max_nodes: MAX_GRAPH_NODES,
            max_edges: MAX_GRAPH_EDGES,
            max_use_sites_per_node: MAX_GRAPH_USE_SITES_PER_NODE,
            workspace_prefix: self.state.config.read().workspace_prefix.clone(),
        };

        let mut build = tokio::task::block_in_place(|| {
            let src = BackendGraphSource {
                backend: self,
                open: self.prepare_graph_sites(&ruleset, &req.workspace_prefix),
            };
            build_graph(&src, &req)
        });

        // Owner, definition and closed-site lookups take short, independent
        // guards. Never publish a graph assembled across index or rule changes.
        {
            let rules = self.state.rules.read();
            let info = self.state.info_service.read();
            if rules
                .ruleset
                .as_ref()
                .is_none_or(|rs| !Arc::ptr_eq(rs, &ruleset))
                || !index.ptr_eq(&Arc::downgrade(&info.type_index))
                || aliases_pending != info.type_index.has_instance_name_changes()
            {
                return Err(Error {
                    code: ErrorCode::ContentModified,
                    message: "getGraphData: workspace changed during graph traversal; try again"
                        .into(),
                    data: None,
                });
            }
            self.fill_display_names(&mut build.nodes, &ruleset, &info.type_index);
        }

        if build.nodes.is_empty() {
            if let Some(root) = &req.root_instance {
                return Err(Error::invalid_params(format!(
                    "getGraphData: no instance named '{root}' of entity type '{}' in the workspace",
                    req.entity_type
                )));
            }
            return Err(Error::invalid_params(format!(
                "getGraphData: no instances of entity type '{}' in the workspace",
                req.entity_type
            )));
        }

        build.add_truncation_notice(&req.entity_type);
        if build.truncated() {
            self.client
                .log_message(
                    tower_lsp::lsp_types::MessageType::WARNING,
                    format!(
                        "getGraphData({}, depth {}): truncated: {} node(s) omitted, \
                         {} use site(s) omitted, edge cap {} reached: {}",
                        req.entity_type,
                        req.depth,
                        build.omitted,
                        build.omitted_use_sites,
                        build.edge_cap,
                        build.edge_cap_reached,
                    ),
                )
                .await;
        }
        tracing::info!(
            entity_type = %req.entity_type,
            depth = req.depth,
            nodes = build.nodes.len(),
            omitted = build.omitted,
            omitted_use_sites = build.omitted_use_sites,
            edge_cap_reached = build.edge_cap_reached,
            "getGraphData"
        );

        Ok(Some(Value::Array(
            build.nodes.iter().map(GraphNode::to_json).collect(),
        )))
    }

    fn fill_display_names(
        &self,
        nodes: &mut [GraphNode],
        ruleset: &cwtools_rules::rules_types::RuleSet,
        index: &cwtools_info::TypeIndex,
    ) {
        // Lock order: rules -> info_service -> loc_text (as in hover).
        let loc_text = self.state.loc_text.read();
        if loc_text.is_empty() {
            return;
        }
        for node in nodes {
            let mut keys: Vec<String> = Vec::new();
            if let Some(k) = index.primary_loc_key(&node.entity_type, &node.id) {
                keys.push(k.to_ascii_lowercase());
            }
            if let Some(&i) = ruleset.type_by_name().get(&node.entity_type) {
                for loc in &ruleset.types[i].localisation {
                    if loc.explicit_field.is_none() && (loc.primary || loc.required) {
                        keys.push(loc.derived_key(&node.id).to_ascii_lowercase());
                    }
                }
            }
            node.name = keys
                .iter()
                .find_map(|key| loc_text.get(key.as_str()))
                .and_then(|mut translations| translations.next())
                .map(|(_, text)| truncate_label(text));
        }
    }
}

/// Orders the instances around a cursor innermost first: latest start, then
/// earliest end, then type and name.
fn innermost_first(
    (left_type, left): &(&str, &cwtools_info::TypeInstance),
    (right_type, right): &(&str, &cwtools_info::TypeInstance),
) -> std::cmp::Ordering {
    (right.location.line, right.location.col)
        .cmp(&(left.location.line, left.location.col))
        .then_with(|| left.location.end.cmp(&right.location.end))
        .then_with(|| left_type.cmp(right_type))
        .then_with(|| left.name.cmp(&right.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc(line: u32, col: u16, end_line: u32, end_col: u16) -> SourceLocation {
        SourceLocation {
            line,
            col,
            end: (end_line, end_col),
        }
    }

    fn entity(type_name: &str, name: &str, file: &str, location: SourceLocation) -> GraphEntity {
        GraphEntity {
            type_name: type_name.to_string(),
            name: name.to_string(),
            file_uri: file.to_string(),
            location,
        }
    }

    #[derive(Default)]
    struct FakeSource {
        entities: Vec<GraphEntity>,
        sites: HashMap<(String, String), Vec<(String, SourceLocation)>>,
    }

    impl FakeSource {
        fn with_entities(entities: Vec<GraphEntity>) -> Self {
            Self {
                entities,
                sites: HashMap::new(),
            }
        }

        fn add_site(&mut self, type_name: &str, name: &str, file: &str, site: SourceLocation) {
            self.sites
                .entry((type_name.to_string(), name.to_ascii_lowercase()))
                .or_default()
                .push((file.to_string(), site));
        }
    }

    impl GraphSource for FakeSource {
        fn unrooted_seeds(
            &self,
            type_name: &str,
            builder: &mut GraphBuilder,
            budget: usize,
        ) -> (usize, Vec<GraphEntity>) {
            builder.select_seeds(
                type_name,
                self.entities
                    .iter()
                    .filter(|e| e.type_name == type_name)
                    .map(|e| (e.file_uri.as_str(), e.name.as_str(), e.location)),
                budget,
            )
        }

        fn instances(&self, type_name: &str) -> Vec<GraphEntity> {
            self.entities
                .iter()
                .filter(|e| e.type_name == type_name)
                .cloned()
                .collect()
        }

        fn instances_named(&self, type_name: &str, name: &str) -> Vec<GraphEntity> {
            self.entities
                .iter()
                .filter(|e| e.type_name == type_name && e.name.eq_ignore_ascii_case(name))
                .cloned()
                .collect()
        }

        fn use_sites(&self, type_name: &str, name: &str, limit: usize) -> GraphUseSites {
            let sites = self
                .sites
                .get(&(type_name.to_string(), name.to_ascii_lowercase()));
            GraphUseSites {
                sites: sites.into_iter().flatten().take(limit).cloned().collect(),
                omitted: sites.map_or(0, |sites| sites.len().saturating_sub(limit)),
            }
        }

        fn instances_in_file(&self, file_uri: &str) -> Vec<GraphEntity> {
            self.entities
                .iter()
                .filter(|e| e.file_uri == file_uri)
                .cloned()
                .collect()
        }
    }

    fn request(entity_type: &str, depth: u32) -> GraphRequest {
        GraphRequest {
            entity_type: entity_type.to_string(),
            root_instance: None,
            depth,
            related_types: Vec::new(),
            max_nodes: MAX_GRAPH_NODES,
            max_edges: MAX_GRAPH_EDGES,
            max_use_sites_per_node: MAX_GRAPH_USE_SITES_PER_NODE,
            workspace_prefix: None,
        }
    }

    fn prereq_chain() -> FakeSource {
        let mut src = FakeSource::with_entities(vec![
            entity("focus", "focus_a", "file:///f.txt", loc(1, 0, 10, 1)),
            entity("focus", "focus_b", "file:///f.txt", loc(11, 0, 20, 1)),
            entity("focus", "focus_c", "file:///f.txt", loc(21, 0, 30, 1)),
        ]);
        src.add_site("focus", "focus_a", "file:///f.txt", loc(15, 8, 15, 20));
        src.add_site("focus", "focus_b", "file:///f.txt", loc(25, 8, 25, 20));
        src
    }

    fn edges(build: &GraphBuild) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for node in &build.nodes {
            for r in &node.references {
                if r.is_outgoing {
                    out.push((node.id.clone(), r.key.clone()));
                } else {
                    out.push((r.key.clone(), node.id.clone()));
                }
            }
        }
        out.sort();
        out
    }

    fn edge_builder(edge_cap: usize) -> GraphBuilder {
        let req = request("focus", 1);
        let mut builder = GraphBuilder::new(edge_cap);
        for name in ["a", "b", "c"] {
            assert!(matches!(
                builder.push(
                    entity("focus", name, "file:///f.txt", loc(1, 0, 10, 1)),
                    &req,
                    3,
                ),
                Slot::New(_)
            ));
        }
        builder
    }

    #[test]
    fn test_graph_builder_enforces_edge_cap() {
        let mut zero = edge_builder(0);
        assert_eq!(zero.add_edge(0, 1), EdgeResult::Full);
        assert!(zero.edge_cap_reached);
        assert!(zero.edges.is_empty());
        assert!(zero.nodes.iter().all(|node| node.references.is_empty()));

        let mut full = edge_builder(1);
        assert_eq!(full.add_edge(0, 1), EdgeResult::Added);
        assert_eq!(full.add_edge(0, 1), EdgeResult::Ignored);
        assert_eq!(full.add_edge(0, 0), EdgeResult::Ignored);
        assert!(!full.edge_cap_reached);
        assert_eq!(full.add_edge(1, 2), EdgeResult::Full);
        assert!(full.edge_cap_reached);
        assert_eq!(full.edges.len(), 1);
        assert_eq!(full.nodes[0].references.len(), 1);
        assert!(full.nodes[1].references.is_empty());
    }

    #[test]
    fn test_graph_nodes_and_edges_from_use_sites() {
        let src = prereq_chain();
        let build = build_graph(&src, &request("focus", 3));

        let mut ids: Vec<&str> = build.nodes.iter().map(|n| n.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["focus_a", "focus_b", "focus_c"]);
        assert_eq!(
            edges(&build),
            [
                ("focus_b".to_string(), "focus_a".to_string()),
                ("focus_c".to_string(), "focus_b".to_string()),
            ]
        );
        assert_eq!(build.seed_total, 3);
        assert!(!build.truncated());
    }

    #[test]
    fn test_rooted_graph_seeds_one_instance_and_uses_the_full_walk_budget() {
        let mut src = FakeSource::with_entities(vec![
            entity("focus", "focus_a", "file:///f.txt", loc(1, 0, 10, 1)),
            entity("focus", "focus_b", "file:///f.txt", loc(11, 0, 20, 1)),
            entity("decision", "unrelated", "file:///d.txt", loc(1, 0, 10, 1)),
        ]);
        src.add_site("focus", "focus_a", "file:///f.txt", loc(15, 4, 15, 9));

        let mut req = request("focus", 3);
        req.root_instance = Some("FOCUS_A".to_string());
        req.related_types = vec!["decision".to_string()];
        req.max_nodes = 2;
        let build = build_graph(&src, &req);

        let mut ids: Vec<&str> = build.nodes.iter().map(|node| node.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["focus_a", "focus_b"]);
        assert_eq!(build.seed_total, 1);
        assert!(!build.truncated());

        // With a one-node cap, the root consumes the seed budget but traversal
        // can still reach one node; the disconnected related type is not seeded.
        req.max_nodes = 1;
        let capped = build_graph(&src, &req);
        assert_eq!(capped.nodes.len(), 1);
        assert_eq!(capped.seed_total, 1);
        assert_eq!(capped.omitted, 1);
        assert!(capped.truncated());
    }

    #[test]
    fn test_graph_node_conforms_to_wire_format() {
        let src = prereq_chain();
        let build = build_graph(&src, &request("focus", 3));
        let node = build
            .nodes
            .iter()
            .find(|n| n.id == "focus_b")
            .expect("focus_b node");
        let json = node.to_json();

        assert_eq!(json["id"], "focus_b");
        assert_eq!(json["isPrimary"], true);
        assert_eq!(json["entityType"], "focus");
        assert_eq!(json["entityTypeDisplayName"], "Focus");
        assert_eq!(json["abbreviation"], "F");
        assert_eq!(json["location"]["filename"], "/f.txt");
        assert_eq!(json["location"]["line"], 11);
        assert_eq!(json["location"]["column"], 1);
        assert_eq!(json["references"][0]["key"], "focus_a");
        assert_eq!(json["references"][0]["isOutgoing"], true);
        assert!(json.get("name").is_none());
        assert!(json["references"][0].get("label").is_none());
    }

    #[test]
    fn test_graph_depth_bounds_the_walk() {
        let src = prereq_chain();
        let build = build_graph(&src, &request("focus", 1));
        assert_eq!(build.nodes.len(), 3);
        assert_eq!(edges(&build).len(), 2);

        let mut src = FakeSource::with_entities(vec![
            entity("focus", "focus_a", "file:///f.txt", loc(1, 0, 10, 1)),
            entity("decision", "dec_b", "file:///d.txt", loc(1, 0, 10, 1)),
            entity("event", "evt_c", "file:///e.txt", loc(1, 0, 10, 1)),
        ]);
        src.add_site("focus", "focus_a", "file:///d.txt", loc(5, 4, 5, 9));
        src.add_site("decision", "dec_b", "file:///e.txt", loc(5, 4, 5, 9));

        let shallow = build_graph(&src, &request("focus", 1));
        let mut ids: Vec<&str> = shallow.nodes.iter().map(|n| n.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["dec_b", "focus_a"]);

        let deep = build_graph(&src, &request("focus", 2));
        let mut ids: Vec<&str> = deep.nodes.iter().map(|n| n.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["dec_b", "evt_c", "focus_a"]);
        assert_eq!(
            edges(&deep),
            [
                ("dec_b".to_string(), "focus_a".to_string()),
                ("evt_c".to_string(), "dec_b".to_string()),
            ]
        );
    }

    #[test]
    fn test_graph_cycle_terminates_without_duplicates() {
        let mut src = FakeSource::with_entities(vec![
            entity("focus", "a", "file:///f.txt", loc(1, 0, 10, 1)),
            entity("focus", "b", "file:///f.txt", loc(11, 0, 20, 1)),
            entity("focus", "c", "file:///f.txt", loc(21, 0, 30, 1)),
        ]);
        src.add_site("focus", "a", "file:///f.txt", loc(15, 4, 15, 9));
        src.add_site("focus", "b", "file:///f.txt", loc(25, 4, 25, 9));
        src.add_site("focus", "c", "file:///f.txt", loc(5, 4, 5, 9));
        src.add_site("focus", "a", "file:///f.txt", loc(6, 4, 6, 9));

        let build = build_graph(&src, &request("focus", 100));
        assert_eq!(build.nodes.len(), 3);
        assert_eq!(
            edges(&build),
            [
                ("a".to_string(), "c".to_string()),
                ("b".to_string(), "a".to_string()),
                ("c".to_string(), "b".to_string()),
            ]
        );
    }

    #[test]
    fn test_graph_node_cap_truncates_and_reports() {
        let entities: Vec<GraphEntity> = (0..10)
            .map(|i| {
                entity(
                    "focus",
                    &format!("focus_{i:02}"),
                    "file:///f.txt",
                    loc(1 + i * 10, 0, 9 + i * 10, 1),
                )
            })
            .collect();
        let src = FakeSource::with_entities(entities);
        let mut req = request("focus", 3);
        req.max_nodes = 4;

        let mut build = build_graph(&src, &req);
        assert_eq!(build.nodes.len(), 2);
        assert_eq!(build.seed_total, 10);
        assert_eq!(build.omitted, 8);
        assert!(build.truncated());
        let ids: Vec<&str> = build.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["focus_00", "focus_01"]);

        build.add_truncation_notice("focus");
        for node in &build.nodes {
            let notice = node
                .details
                .iter()
                .find(|d| d.key == "truncated")
                .expect("every node carries the truncation notice");
            assert_eq!(
                notice.values[0],
                "showing 2 of 10 nodes (cap 4); 10 focus instance(s) matched"
            );
        }
    }

    #[test]
    fn test_graph_walk_uses_the_budget_the_seeds_left() {
        let mut entities: Vec<GraphEntity> = (0..3)
            .map(|i| {
                entity(
                    "focus",
                    &format!("focus_{i}"),
                    "file:///f.txt",
                    loc(1 + i * 10, 0, 9 + i * 10, 1),
                )
            })
            .collect();
        let mut src_entities: Vec<GraphEntity> = (0..3)
            .map(|i| {
                entity(
                    "decision",
                    &format!("dec_{i}"),
                    &format!("file:///d{i}.txt"),
                    loc(1, 0, 9, 1),
                )
            })
            .collect();
        entities.append(&mut src_entities);
        let mut src = FakeSource::with_entities(entities);
        for i in 0..3 {
            src.add_site(
                "focus",
                &format!("focus_{i}"),
                &format!("file:///d{i}.txt"),
                loc(5, 4, 5, 9),
            );
        }

        let mut req = request("focus", 3);
        req.max_nodes = 4;
        let build = build_graph(&src, &req);
        let ids: Vec<&str> = build.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["focus_0", "focus_1", "dec_0", "dec_1"]);
        assert_eq!(
            edges(&build),
            [
                ("dec_0".to_string(), "focus_0".to_string()),
                ("dec_1".to_string(), "focus_1".to_string()),
            ]
        );
    }

    #[test]
    fn test_graph_related_types_gate_which_types_join() {
        let mut src = FakeSource::with_entities(vec![
            entity("focus", "focus_a", "file:///f.txt", loc(1, 0, 10, 1)),
            entity("decision", "dec_b", "file:///d.txt", loc(1, 0, 10, 1)),
            entity("event", "evt_c", "file:///e.txt", loc(1, 0, 10, 1)),
        ]);
        src.add_site("focus", "focus_a", "file:///d.txt", loc(5, 4, 5, 9));
        src.add_site("focus", "focus_a", "file:///e.txt", loc(5, 4, 5, 9));

        let open = build_graph(&src, &request("focus", 2));
        assert_eq!(open.nodes.len(), 3);

        let mut req = request("focus", 2);
        req.related_types = vec!["decision".to_string()];
        let gated = build_graph(&src, &req);
        let mut ids: Vec<&str> = gated.nodes.iter().map(|n| n.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["dec_b", "focus_a"]);
        assert_eq!(
            edges(&gated),
            [("dec_b".to_string(), "focus_a".to_string())]
        );
    }

    #[test]
    fn test_graph_marks_seed_type_primary_and_labels_crossing_edges() {
        let mut src = FakeSource::with_entities(vec![
            entity("focus", "focus_a", "file:///f.txt", loc(1, 0, 10, 1)),
            entity("decision", "dec_b", "file:///d.txt", loc(1, 0, 10, 1)),
        ]);
        src.add_site("focus", "focus_a", "file:///d.txt", loc(5, 4, 5, 9));

        let build = build_graph(&src, &request("focus", 2));
        let focus = build.nodes.iter().find(|n| n.id == "focus_a").unwrap();
        let decision = build.nodes.iter().find(|n| n.id == "dec_b").unwrap();
        assert!(focus.is_primary);
        assert!(!decision.is_primary);
        assert_eq!(decision.references[0].label.as_deref(), Some("focus"));
        assert_eq!(
            decision.entity_type_display_name.as_deref(),
            Some("Decision")
        );
        assert_eq!(decision.abbreviation.as_deref(), Some("D"));
    }

    #[test]
    fn test_graph_attributes_a_use_site_to_the_innermost_definition() {
        let mut src = FakeSource::with_entities(vec![
            entity("focus_tree", "tree", "file:///f.txt", loc(1, 0, 40, 1)),
            entity("focus", "focus_a", "file:///f.txt", loc(3, 4, 10, 5)),
            entity("focus", "focus_b", "file:///f.txt", loc(12, 4, 20, 5)),
        ]);
        src.add_site("focus", "focus_a", "file:///f.txt", loc(15, 8, 15, 20));

        let build = build_graph(&src, &request("focus", 2));
        assert_eq!(
            edges(&build),
            [("focus_b".to_string(), "focus_a".to_string())]
        );
        assert!(build.nodes.iter().all(|n| n.id != "tree"));
    }

    #[test]
    fn test_graph_attributes_a_use_site_to_a_whole_file_definition() {
        let mut src = FakeSource::with_entities(vec![
            entity("state", "12", "file:///states/12.txt", loc(1, 0, 40, 1)),
            entity(
                "country_history",
                "GER",
                "file:///history/GER.txt",
                loc(1, 0, 1, 0),
            ),
        ]);
        src.add_site("state", "12", "file:///history/GER.txt", loc(3, 0, 3, 12));

        let build = build_graph(&src, &request("state", 2));
        assert_eq!(edges(&build), [("GER".to_string(), "12".to_string())]);
    }

    #[test]
    fn test_graph_ignores_use_sites_outside_any_definition() {
        let mut src = FakeSource::with_entities(vec![entity(
            "focus",
            "focus_a",
            "file:///f.txt",
            loc(1, 0, 10, 1),
        )]);
        src.add_site("focus", "focus_a", "file:///loose.txt", loc(5, 4, 5, 9));

        let build = build_graph(&src, &request("focus", 5));
        assert_eq!(build.nodes.len(), 1);
        assert!(edges(&build).is_empty());
    }

    #[test]
    fn test_graph_duplicate_names_collapse_to_one_node() {
        let src = FakeSource::with_entities(vec![
            entity("focus", "dup", "file:///a.txt", loc(1, 0, 10, 1)),
            entity("focus", "DUP", "file:///b.txt", loc(1, 0, 10, 1)),
        ]);
        let build = build_graph(&src, &request("focus", 2));
        assert_eq!(build.nodes.len(), 1);
        assert_eq!(build.seed_total, 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn graph_prepares_open_sites_once_and_sees_edits_on_the_next_request() {
        use crate::navigation::GRAPH_PREPARATIONS;
        use cwtools_parser::parser::parse_string;

        const URI: &str = "file:///mod/common/national_focus/2.txt";
        let graph = BenchGraphRequest::open_chain(6);
        let state = &graph.backend.state;
        // The new spelling exists only in this AST's overlay. Replacing the
        // document during the walk must not drop the old region too early.
        let text = "focus = { id = f_2 unlock_F_1 = yes }";
        let ast = parse_string(text, &state.string_table.with_overlay());
        crate::testing::open_document(&graph.backend, URI, text);
        assert!(state.documents.lock().set_ast(URI, 1, Arc::new(ast)));
        GRAPH_PREPARATIONS.set(0);
        AFTER_FIRST_LOOKUP.set(Some(|backend| {
            let text = "focus = { id = f_2 }";
            let ast = parse_string(text, &backend.state.string_table.with_overlay());
            let mut docs = backend
                .state
                .documents
                .try_lock()
                .expect("walk released documents");
            docs.change(URI, 2, text.into()).unwrap();
            assert!(docs.set_ast(URI, 2, Arc::new(ast)));
        }));
        let first = graph.run().await;
        assert_eq!(first.as_array().unwrap().len(), 6);
        assert_eq!(GRAPH_PREPARATIONS.get(), 1);
        let second = graph.run().await;
        assert_eq!(second.as_array().unwrap().len(), 2);
        assert_eq!(GRAPH_PREPARATIONS.get(), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn graph_rejects_mid_walk_file_replacement_alias_refresh_or_rules_reload() {
        let edits: [fn(&Backend); 3] = [
            |backend| {
                let mut info = backend
                    .state
                    .info_service
                    .try_write()
                    .expect("walk released index");
                info.clear_file("file:///mod/common/national_focus/2.txt");
            },
            |backend| {
                let rules = backend.state.rules.read().ruleset.clone().unwrap();
                let mut info = backend.state.info_service.write();
                let index = Arc::downgrade(&info.type_index);
                assert!(info.refresh_alias_key_names(&rules).is_some());
                assert!(index.ptr_eq(&Arc::downgrade(&info.type_index)));
            },
            |backend| {
                let mut rules = backend
                    .state
                    .rules
                    .try_write()
                    .expect("walk released rules");
                rules.ruleset = Some(Arc::new(rules.ruleset.as_deref().unwrap().clone()));
            },
        ];
        for edit in edits {
            let graph = BenchGraphRequest::open_chain(6);
            AFTER_FIRST_LOOKUP.set(Some(edit));
            let err = graph
                .backend
                .get_graph_data(&graph.arguments)
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::ContentModified);
        }
    }

    #[test]
    fn backend_graph_counts_only_closed_and_live_sites_under_the_cap() {
        let graph = BenchGraphRequest::open_chain(6);
        let backend = &graph.backend;
        // An open file without an AST must still mask its stale indexed edge.
        crate::testing::open_document(backend, "file:///mod/common/national_focus/3.txt", "");
        for i in [4, 5] {
            backend
                .state
                .documents
                .lock()
                .remove(&format!("file:///mod/common/national_focus/{i}.txt"))
                .unwrap();
        }
        let rules = backend.state.rules.read().ruleset.clone().unwrap();
        let prefix = backend.state.config.read().workspace_prefix.clone();
        let source = BackendGraphSource {
            backend,
            open: backend.prepare_graph_sites(&rules, &prefix),
        };
        let mut req = rooted("focus", "f_0");
        req.max_use_sites_per_node = 1;
        let build = build_graph(&source, &req);
        let ids: Vec<_> = build.nodes.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(ids, ["f_0", "f_1", "f_2"]);
        assert_eq!(build.omitted_use_sites, 2, "only the two closed callers");
    }

    #[test]
    fn backend_graph_source_bounds_high_fanout_before_graph_walk() {
        use crate::navigation::test_rules::type_ref_ruleset;
        use crate::testing::test_backend;
        use cwtools_parser::parser::parse_string;

        let backend = test_backend();
        let state = backend.state.clone();
        let rules = type_ref_ruleset();
        state.rules.write().ruleset = Some(Arc::new(rules.clone()));
        {
            let mut info = state.info_service.write();
            let definition = parse_string(
                "my_type = { id = my_instance kind = alpha active = yes name = title }\n",
                &state.string_table,
            );
            info.index_file_with_path(
                "file:///definition.txt",
                &definition,
                &state.string_table,
                &rules,
                "events/definition.txt",
            );
            for idx in 0..64 {
                let source = parse_string("foo = { base = my_instance }\n", &state.string_table);
                info.index_file_with_path(
                    &format!("file:///caller-{idx}.txt"),
                    &source,
                    &state.string_table,
                    &rules,
                    "events/caller.txt",
                );
            }
        }

        let source = BackendGraphSource {
            backend: &backend,
            open: backend.prepare_graph_sites(&rules, &None),
        };
        let bounded = source.use_sites("my_type", "my_instance", 3);

        assert_eq!(bounded.sites.len(), 3);
        assert_eq!(bounded.omitted, 61);
    }

    fn dense_use_site_source() -> FakeSource {
        let mut entities = vec![entity(
            "focus",
            "root",
            "file:///root.txt",
            loc(1, 0, 10, 1),
        )];
        for i in 0..8 {
            entities.push(entity(
                "owner",
                &format!("owner_{i}"),
                &format!("file:///owners/{i}.txt"),
                loc(1, 0, 10, 1),
            ));
        }
        let mut src = FakeSource::with_entities(entities);
        for i in 0..8 {
            src.add_site(
                "focus",
                "root",
                &format!("file:///owners/{i}.txt"),
                loc(5, 0, 5, 4),
            );
        }
        src
    }

    #[test]
    fn test_graph_bounds_dense_use_sites_and_reports_truncation() {
        let src = dense_use_site_source();
        let mut req = request("focus", 2);
        req.max_nodes = 20;
        req.max_edges = 20;
        req.max_use_sites_per_node = 3;

        let mut build = build_graph(&src, &req);
        assert_eq!(build.nodes.len(), 4);
        assert_eq!(edges(&build).len(), 3);
        assert_eq!(build.omitted_use_sites, 5);
        assert!(!build.edge_cap_reached);
        assert!(build.truncated());

        build.add_truncation_notice("focus");
        let Some(notice) = build.nodes[0]
            .details
            .iter()
            .find(|detail| detail.key == "truncated")
        else {
            panic!("truncation must be visible in graph details");
        };
        assert_eq!(
            notice.values,
            ["omitted 5 use site(s) after applying the per-node cap of 3"]
        );
    }

    #[test]
    fn test_graph_edge_budget_stops_dense_walk_and_reports_truncation() {
        let src = dense_use_site_source();
        let mut req = request("focus", 2);
        req.max_nodes = 20;
        req.max_edges = 3;
        req.max_use_sites_per_node = 8;

        let mut build = build_graph(&src, &req);
        assert_eq!(build.nodes.len(), 4);
        assert_eq!(edges(&build).len(), 3);
        assert_eq!(build.omitted_use_sites, 0);
        assert!(build.edge_cap_reached);
        assert!(build.truncated());

        build.add_truncation_notice("focus");
        let Some(notice) = build.nodes[0]
            .details
            .iter()
            .find(|detail| detail.key == "truncated")
        else {
            panic!("truncation must be visible in graph details");
        };
        assert_eq!(
            notice.values,
            ["edge cap of 3 reached; connections beyond it were not included"]
        );
    }

    #[test]
    fn test_graph_deduplicates_and_ignores_self_edges_without_spending_edge_budget() {
        let mut src = FakeSource::with_entities(vec![
            entity("focus", "a", "file:///f.txt", loc(1, 0, 10, 1)),
            entity("focus", "b", "file:///f.txt", loc(11, 0, 20, 1)),
        ]);
        src.add_site("focus", "a", "file:///f.txt", loc(15, 0, 15, 1));
        src.add_site("focus", "a", "file:///f.txt", loc(15, 0, 15, 1));
        src.add_site("focus", "a", "file:///f.txt", loc(5, 0, 5, 1));
        let mut req = request("focus", 2);
        req.max_edges = 1;

        let build = build_graph(&src, &req);
        assert_eq!(edges(&build), [("b".to_string(), "a".to_string())]);
        assert!(!build.edge_cap_reached);
        assert!(!build.truncated());
    }

    /// Owners met again through more use sites keep one edge, and owners past
    /// the node budget are omitted once each however often they recur.
    #[test]
    fn test_graph_repeated_owners_past_the_node_budget_are_omitted_once() {
        let mut src = FakeSource::with_entities(vec![
            entity("focus", "target", "file:///t.txt", loc(1, 0, 5, 1)),
            entity("focus", "o1", "file:///o.txt", loc(1, 0, 10, 1)),
            entity("focus", "o2", "file:///o.txt", loc(11, 0, 20, 1)),
            entity("focus", "o3", "file:///o.txt", loc(21, 0, 30, 1)),
        ]);
        for line in [2, 3, 12, 13, 22, 23, 4] {
            src.add_site("focus", "target", "file:///o.txt", loc(line, 0, line, 1));
        }
        let mut req = request("focus", 1);
        req.root_instance = Some("target".to_string());
        req.max_nodes = 2;

        let build = build_graph(&src, &req);
        let ids: Vec<&str> = build.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["target", "o1"]);
        assert_eq!(edges(&build), [("o1".to_string(), "target".to_string())]);
        assert_eq!(build.omitted, 2);
        assert!(!build.edge_cap_reached);
        assert!(build.truncated());
    }

    #[test]
    fn test_owner_index_keeps_innermost_overlap_and_whole_file_fallback() {
        let index = OwnerIndex::new(vec![
            entity("history", "whole_file", "file:///f.txt", loc(1, 0, 1, 0)),
            entity("focus", "outer", "file:///f.txt", loc(1, 0, 100, 1)),
            entity("focus", "overlap", "file:///f.txt", loc(3, 0, 20, 1)),
            entity("focus", "inner", "file:///f.txt", loc(10, 0, 15, 1)),
            entity("focus", "later", "file:///f.txt", loc(12, 0, 90, 1)),
        ]);
        let owner_at = |site| index.innermost_owner(site).map(|owner| owner.name.as_str());

        assert_eq!(owner_at(loc(11, 0, 11, 1)), Some("inner"));
        assert_eq!(owner_at(loc(13, 0, 13, 1)), Some("later"));
        assert_eq!(owner_at(loc(95, 0, 95, 1)), Some("outer"));
        assert_eq!(owner_at(loc(150, 0, 150, 1)), Some("whole_file"));
    }

    #[test]
    fn test_humanize_and_abbreviate_handle_odd_type_names() {
        assert_eq!(humanize_type_name("national_focus"), "National Focus");
        assert_eq!(abbreviate_type_name("national_focus"), "NF");
        assert_eq!(abbreviate_type_name("_leading"), "L");
        assert_eq!(humanize_type_name("a__b"), "A B");
        assert_eq!(abbreviate_type_name(""), "");
    }

    /// Rooted seeding as it was before #1434, kept as the oracle: copy every
    /// instance, sort them all, keep the first case-insensitive match.
    fn legacy_rooted_seed(mut instances: Vec<GraphEntity>, root: &str) -> Option<GraphEntity> {
        instances.sort_by(|a, b| {
            (&a.file_uri, a.location.line, a.location.col, &a.name).cmp(&(
                &b.file_uri,
                b.location.line,
                b.location.col,
                &b.name,
            ))
        });
        instances
            .into_iter()
            .find(|entity| entity.name.eq_ignore_ascii_case(root))
    }

    /// Preserve the old full stable sort for both kinds of request.
    struct LegacySource<'a, S: GraphSource + ?Sized>(&'a S);

    impl<S: GraphSource + ?Sized> GraphSource for LegacySource<'_, S> {
        fn unrooted_seeds(
            &self,
            type_name: &str,
            _: &mut GraphBuilder,
            _: usize,
        ) -> (usize, Vec<GraphEntity>) {
            let mut instances = self.0.instances(type_name);
            instances.sort_by(seed_order);
            (instances.len(), instances)
        }

        fn instances(&self, type_name: &str) -> Vec<GraphEntity> {
            self.0.instances(type_name)
        }

        fn instances_named(&self, type_name: &str, name: &str) -> Vec<GraphEntity> {
            legacy_rooted_seed(self.0.instances(type_name), name)
                .into_iter()
                .collect()
        }

        fn use_sites(&self, type_name: &str, name: &str, limit: usize) -> GraphUseSites {
            self.0.use_sites(type_name, name, limit)
        }

        fn instances_in_file(&self, file_uri: &str) -> Vec<GraphEntity> {
            self.0.instances_in_file(file_uri)
        }
    }

    type EntityKey = (String, String, String, u32, u16, (u32, u16));

    fn entity_key(entity: &GraphEntity) -> EntityKey {
        let GraphEntity {
            type_name,
            name,
            file_uri,
            location,
        } = entity;
        let SourceLocation { line, col, end } = *location;
        (
            type_name.clone(),
            name.clone(),
            file_uri.clone(),
            line,
            col,
            end,
        )
    }

    fn assert_same_build(label: &str, actual: &GraphBuild, expected: &GraphBuild) {
        let GraphBuild {
            nodes,
            seed_total,
            omitted,
            cap,
            omitted_use_sites,
            use_site_cap,
            edge_cap_reached,
            edge_cap,
        } = actual;
        assert_eq!(nodes, &expected.nodes, "{label}: nodes");
        assert_eq!(*seed_total, expected.seed_total, "{label}: seed_total");
        assert_eq!(*omitted, expected.omitted, "{label}: omitted");
        assert_eq!(*cap, expected.cap, "{label}: cap");
        assert_eq!(
            *omitted_use_sites, expected.omitted_use_sites,
            "{label}: omitted_use_sites"
        );
        assert_eq!(
            *use_site_cap, expected.use_site_cap,
            "{label}: use_site_cap"
        );
        assert_eq!(
            *edge_cap_reached, expected.edge_cap_reached,
            "{label}: edge_cap_reached"
        );
        assert_eq!(*edge_cap, expected.edge_cap, "{label}: edge_cap");
    }

    /// The new build, the oracle-seeded build and (for a rooted request) the
    /// selected entity itself, `end` included, must all agree.
    fn assert_matches_legacy<S: GraphSource + ?Sized>(label: &str, src: &S, req: &GraphRequest) {
        let actual = build_graph(src, req);
        let expected = build_graph(&LegacySource(src), req);
        assert_same_build(label, &actual, &expected);

        if let Some(root) = &req.root_instance {
            let seed = rooted_seed(src, &req.entity_type, root);
            let legacy = legacy_rooted_seed(src.instances(&req.entity_type), root);
            assert_eq!(
                seed.as_ref().map(entity_key),
                legacy.as_ref().map(entity_key),
                "{label}: selected seed"
            );
            assert_eq!(actual.seed_total, usize::from(seed.is_some()), "{label}");
        }
    }

    fn rooted(entity_type: &str, root: &str) -> GraphRequest {
        let mut req = request(entity_type, 3);
        req.root_instance = Some(root.to_string());
        req
    }

    fn focus(name: &str, file: &str, line: u32, col: u16) -> GraphEntity {
        entity("focus", name, file, loc(line, col, line + 5, 1))
    }

    /// The only node a rooted build over `entities` seeds, as `(id, file, line, column)`.
    fn seeded(entities: Vec<GraphEntity>, root: &str) -> (String, String, u32, u32) {
        let src = FakeSource::with_entities(entities);
        let req = rooted("focus", root);
        assert_matches_legacy(root, &src, &req);
        let build = build_graph(&src, &req);
        assert_eq!(build.seed_total, 1);
        let node = &build.nodes[0];
        let location = node.location.as_ref().expect("a seed has a location");
        (
            node.id.clone(),
            location.filename.clone(),
            location.line,
            location.column,
        )
    }

    fn display(uri: &str) -> String {
        uri_to_display_path(uri)
    }

    #[test]
    fn test_rooted_seed_is_empty_when_the_root_is_absent() {
        let mut src = FakeSource::with_entities(vec![
            focus("focus_a", "file:///f.txt", 1, 0),
            entity("decision", "missing", "file:///d.txt", loc(1, 0, 5, 1)),
        ]);
        src.add_site("focus", "focus_a", "file:///f.txt", loc(3, 0, 3, 4));
        let req = rooted("focus", "missing");
        assert_matches_legacy("absent", &src, &req);

        let build = build_graph(&src, &req);
        assert!(build.nodes.is_empty());
        assert_eq!(build.seed_total, 0);
        assert!(!build.truncated());
    }

    #[test]
    fn test_rooted_seed_with_one_match_keeps_the_stored_case() {
        let (id, file, line, column) = seeded(
            vec![
                focus("focus_a", "file:///f.txt", 4, 2),
                focus("focus_b", "file:///f.txt", 20, 0),
            ],
            "FOCUS_A",
        );
        assert_eq!(id, "focus_a");
        assert_eq!(file, display("file:///f.txt"));
        assert_eq!((line, column), (4, 3));
    }

    #[test]
    fn test_rooted_seed_picks_the_smallest_file_not_the_first_inserted() {
        let (id, file, line, column) = seeded(
            vec![
                focus("focus_a", "file:///z.txt", 1, 0),
                focus("focus_a", "file:///m.txt", 50, 4),
                focus("focus_a", "file:///b.txt", 9, 2),
            ],
            "focus_a",
        );
        assert_eq!(id, "focus_a");
        assert_eq!(file, display("file:///b.txt"));
        assert_eq!((line, column), (9, 3));
    }

    #[test]
    fn test_rooted_seed_picks_the_smallest_file_across_case_variants() {
        let entities = vec![
            focus("FOCUS_A", "file:///z.txt", 1, 0),
            focus("focus_a", "file:///m.txt", 50, 4),
            focus("Focus_A", "file:///b.txt", 9, 2),
        ];
        for root in ["focus_a", "FOCUS_A", "Focus_A", "fOCUS_a"] {
            let (id, file, line, column) = seeded(entities.clone(), root);
            assert_eq!(id, "Focus_A", "root {root}");
            assert_eq!(file, display("file:///b.txt"), "root {root}");
            assert_eq!((line, column), (9, 3), "root {root}");
        }
    }

    #[test]
    fn test_rooted_seed_picks_the_smallest_line_in_one_file() {
        let (id, _, line, column) = seeded(
            vec![
                focus("focus_a", "file:///f.txt", 30, 0),
                focus("FOCUS_A", "file:///f.txt", 5, 0),
                focus("Focus_A", "file:///f.txt", 12, 0),
            ],
            "focus_a",
        );
        assert_eq!(id, "FOCUS_A");
        assert_eq!((line, column), (5, 1));
    }

    #[test]
    fn test_rooted_seed_picks_the_smallest_column_on_one_line() {
        let (id, _, line, column) = seeded(
            vec![
                focus("focus_a", "file:///f.txt", 5, 9),
                focus("FOCUS_A", "file:///f.txt", 5, 2),
                focus("Focus_A", "file:///f.txt", 5, 4),
            ],
            "focus_a",
        );
        assert_eq!(id, "FOCUS_A");
        assert_eq!((line, column), (5, 3));
    }

    #[test]
    fn test_rooted_seed_breaks_a_position_tie_by_case_sensitive_name() {
        let entities = vec![
            focus("focus_a", "file:///f.txt", 5, 0),
            focus("FOCUS_A", "file:///f.txt", 5, 0),
            focus("Focus_A", "file:///f.txt", 5, 0),
        ];
        // Byte order puts upper case first: "FOCUS_A" < "Focus_A" < "focus_a".
        let mut reversed = entities.clone();
        reversed.reverse();
        for order in [entities, reversed] {
            let (id, ..) = seeded(order, "focus_A");
            assert_eq!(id, "FOCUS_A");
        }
    }

    #[test]
    fn test_rooted_seed_keeps_the_first_of_identical_keys() {
        let first = entity("focus", "focus_a", "file:///f.txt", loc(5, 0, 9, 1));
        let second = entity("focus", "focus_a", "file:///f.txt", loc(5, 0, 40, 1));
        for order in [vec![first.clone(), second.clone()], vec![second, first]] {
            let src = FakeSource::with_entities(order.clone());
            assert_matches_legacy("identical", &src, &rooted("focus", "focus_a"));
            let seed = rooted_seed(&src, "focus", "focus_a").expect("a seed");
            assert_eq!(entity_key(&seed), entity_key(&order[0]));
        }
    }

    #[test]
    fn test_rooted_seed_folds_only_ascii_case() {
        let entities = vec![
            focus("Ünï_a", "file:///b.txt", 1, 0),
            focus("ünï_a", "file:///a.txt", 1, 0),
            focus("Ünï_A", "file:///c.txt", 1, 0),
        ];
        // `Ü` and `ü` stay distinct, so only the ASCII letters fold.
        let (id, file, ..) = seeded(entities.clone(), "Ünï_a");
        assert_eq!((id.as_str(), file), ("Ünï_a", display("file:///b.txt")));
        let (id, file, ..) = seeded(entities.clone(), "ÜNï_A");
        assert_eq!((id.as_str(), file), ("Ünï_a", display("file:///b.txt")));
        let (id, file, ..) = seeded(entities.clone(), "ünï_A");
        assert_eq!((id.as_str(), file), ("ünï_a", display("file:///a.txt")));

        let src = FakeSource::with_entities(entities);
        let build = build_graph(&src, &rooted("focus", "ÜNÏ_A"));
        assert_eq!(build.seed_total, 0);
        assert!(build.nodes.is_empty());
    }

    #[test]
    fn test_rooted_seed_ignores_other_types_with_the_same_name() {
        let mut src = FakeSource::with_entities(vec![
            entity("decision", "focus_a", "file:///a.txt", loc(1, 0, 5, 1)),
            focus("focus_a", "file:///z.txt", 1, 0),
            entity("event", "focus_a", "file:///b.txt", loc(1, 0, 5, 1)),
            entity("decision", "dec_x", "file:///d.txt", loc(1, 0, 5, 1)),
        ]);
        // `dec_x` uses the focus, so it joins through the walk, not the seed.
        src.add_site("focus", "focus_a", "file:///d.txt", loc(3, 0, 3, 4));
        let mut req = rooted("focus", "FOCUS_A");
        req.related_types = vec!["decision".to_string(), "event".to_string()];
        assert_matches_legacy("related", &src, &req);

        let build = build_graph(&src, &req);
        assert_eq!(build.seed_total, 1);
        assert_eq!(build.nodes[0].entity_type, "focus");
        assert!(build.nodes[0].is_primary);
        assert_eq!(build.nodes.len(), 2);
        assert!(!build.nodes[1].is_primary);
    }

    #[test]
    fn test_rooted_seed_matches_the_oracle_under_node_edge_and_use_site_caps() {
        let mut src = FakeSource::with_entities(vec![
            focus("FOCUS_A", "file:///z.txt", 1, 0),
            focus("focus_a", "file:///m.txt", 1, 0),
            focus("Focus_A", "file:///b.txt", 1, 0),
            focus("focus_b", "file:///b.txt", 20, 0),
            focus("focus_c", "file:///b.txt", 40, 0),
            entity("decision", "dec_d", "file:///d.txt", loc(1, 0, 9, 1)),
        ]);
        src.add_site("focus", "focus_a", "file:///b.txt", loc(22, 0, 22, 4));
        src.add_site("focus", "focus_a", "file:///b.txt", loc(42, 0, 42, 4));
        src.add_site("focus", "focus_a", "file:///d.txt", loc(3, 0, 3, 4));
        src.add_site("focus", "focus_b", "file:///b.txt", loc(41, 0, 41, 4));
        src.add_site("decision", "dec_d", "file:///b.txt", loc(2, 0, 2, 4));

        for max_nodes in [1, 2, 3, MAX_GRAPH_NODES] {
            for max_edges in [1, 2, MAX_GRAPH_EDGES] {
                for max_use_sites_per_node in [1, 2, MAX_GRAPH_USE_SITES_PER_NODE] {
                    for depth in [1, 2, 5] {
                        for root in ["focus_a", "FOCUS_B", "absent"] {
                            let mut req = rooted("focus", root);
                            req.depth = depth;
                            req.max_nodes = max_nodes;
                            req.max_edges = max_edges;
                            req.max_use_sites_per_node = max_use_sites_per_node;
                            req.related_types = vec!["decision".to_string()];
                            let label = format!(
                                "{root} nodes {max_nodes} edges {max_edges} sites \
                                 {max_use_sites_per_node} depth {depth}"
                            );
                            assert_matches_legacy(&label, &src, &req);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn test_unrooted_seeding_matches_full_sort_at_and_above_the_cap() {
        let mut src = FakeSource::with_entities(vec![
            focus("late", "file:///z.txt", 1, 0),
            focus("alternate", "file:///z.txt", 2, 0),
            focus("winner", "file:///a.txt", 1, 0),
            focus("WINNER", "file:///a.txt", 1, 0),
            focus("ALTERNATE", "file:///a.txt", 2, 0),
            focus("altErnate", "file:///b.txt", 2, 0),
            entity("decision", "Winner", "file:///0.txt", loc(1, 0, 5, 0)),
            entity("decision", "extra", "file:///0.txt", loc(6, 0, 8, 0)),
        ]);
        src.add_site("focus", "WINNER", "file:///z.txt", loc(1, 1, 1, 4));
        let mut req = request("focus", 2);
        req.related_types = vec!["decision".to_string()];
        for cap in [1, 3, 4, 6, 7, 8] {
            req.max_nodes = cap;
            assert_matches_legacy(&format!("cap {cap}"), &src, &req);
        }
        req.max_nodes = 4;
        let result = build_graph(&src, &req);
        assert_eq!(result.seed_total, 8);
        assert_eq!(result.omitted, 2);
        assert_eq!(
            result
                .nodes
                .iter()
                .map(|node| node.id.as_str())
                .collect::<Vec<_>>(),
            ["WINNER", "ALTERNATE", "late"]
        );
    }

    #[test]
    fn test_unrooted_seeding_preserves_source_order_by_file_and_position() {
        let src = FakeSource::with_entities(vec![
            focus("focus_c", "file:///b.txt", 1, 0),
            focus("focus_b", "file:///a.txt", 9, 0),
            focus("focus_a", "file:///a.txt", 1, 0),
        ]);
        let build = build_graph(&src, &request("focus", 1));
        let ids: Vec<&str> = build.nodes.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(ids, ["focus_a", "focus_b", "focus_c"]);
        assert_eq!(build.seed_total, 3);
    }

    /// xorshift64: enough spread for a reproducible fuzz without a dependency.
    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, bound: u32) -> u32 {
            u32::try_from(self.next() % u64::from(bound)).expect("below a u32 bound")
        }

        fn pick<T: Copy>(&mut self, items: &[T]) -> T {
            let len = u32::try_from(items.len()).expect("a short list");
            items[usize::try_from(self.below(len)).expect("an index")]
        }
    }

    #[test]
    fn test_rooted_seed_matches_the_oracle_on_random_fixtures() {
        const NAMES: [&str; 8] = [
            "focus_a", "FOCUS_A", "Focus_A", "focus_b", "Focus_B", "ünï", "Ünï", "ÜNï",
        ];
        const URIS: [&str; 5] = [
            "file:///c.txt",
            "file:///a.txt",
            "file:///b.txt",
            "file:///a/x.txt",
            "file:///B.txt",
        ];
        const TYPES: [&str; 2] = ["focus", "decision"];

        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
        let mut contested = 0;
        let mut rooted_builds = 0;
        for case in 0..4000 {
            let mut src = FakeSource::default();
            for _ in 0..rng.below(15) {
                let line = 1 + rng.below(3);
                let col = u16::try_from(rng.below(3)).expect("a small column");
                let end_line = line + rng.below(30);
                src.entities.push(entity(
                    rng.pick(&TYPES),
                    rng.pick(&NAMES),
                    rng.pick(&URIS),
                    loc(line, col, end_line, 1),
                ));
            }
            for _ in 0..rng.below(8) {
                let line = 1 + rng.below(30);
                src.add_site(
                    rng.pick(&TYPES),
                    rng.pick(&NAMES),
                    rng.pick(&URIS),
                    loc(line, 0, line, 4),
                );
            }

            let mut req = request("focus", 1 + rng.below(3));
            req.root_instance = match rng.below(6) {
                0 => None,
                1 => Some("absent".to_string()),
                _ => Some(rng.pick(&NAMES).to_string()),
            };
            if rng.below(2) == 0 {
                req.related_types = vec!["decision".to_string()];
            }
            req.max_nodes = rng.pick(&[1, 2, 3, MAX_GRAPH_NODES]);
            req.max_edges = rng.pick(&[1, 2, MAX_GRAPH_EDGES]);
            req.max_use_sites_per_node = rng.pick(&[1, 2, MAX_GRAPH_USE_SITES_PER_NODE]);

            if let Some(root) = &req.root_instance {
                rooted_builds += 1;
                if src.instances_named("focus", root).len() > 1 {
                    contested += 1;
                }
            }
            assert_matches_legacy(&format!("case {case}"), &src, &req);
        }
        // A fixture set that never picks among several matches proves nothing.
        assert!(rooted_builds > 2500, "{rooted_builds} rooted builds");
        assert!(contested > 500, "{contested} builds with several matches");
    }

    #[test]
    fn bench_graph_seeds_like_the_oracle() {
        let graph = BenchGraph::new(
            "focus",
            [
                ("focus_a", "file:///z.txt", 1, 0),
                ("FOCUS_A", "file:///b.txt", 9, 2),
                ("Focus_A", "file:///b.txt", 3, 5),
                ("focus_b", "file:///a.txt", 1, 0),
            ]
            .map(|(name, file, line, col)| (name.to_string(), file.to_string(), line, col)),
        );

        assert_matches_legacy("bench rooted", &graph, &rooted("focus", "FOCUS_a"));
        assert_matches_legacy("bench unrooted", &graph, &request("focus", 1));
        let seed = rooted_seed(&graph, "focus", "focus_a").expect("a seed");
        assert_eq!(
            (
                seed.name.as_str(),
                seed.file_uri.as_str(),
                seed.location.line
            ),
            ("Focus_A", "file:///b.txt", 3)
        );
        assert_eq!(graph.build(Some("FOCUS_A")), (1, 1));
        assert_eq!(graph.build(Some("absent")), (0, 0));
        assert_eq!(graph.build(None), (2, 4));
        assert!(graph.instances("decision").is_empty());
        assert!(graph.instances_named("decision", "focus_a").is_empty());
    }

    #[test]
    fn backend_graph_source_roots_on_the_first_case_insensitive_match() {
        use crate::navigation::test_rules::type_ref_ruleset;
        use crate::testing::test_backend;
        use cwtools_parser::parser::parse_string;

        let backend = test_backend();
        let state = backend.state.clone();
        let rules = type_ref_ruleset();
        state.rules.write().ruleset = Some(Arc::new(rules.clone()));
        {
            let mut info = state.info_service.write();
            // Inserted in the order that makes the winner neither first nor last.
            for (uri, text) in [
                (
                    "file:///zeta.txt",
                    "my_type = { id = MY_INSTANCE kind = alpha }\n",
                ),
                (
                    "file:///mid.txt",
                    "my_type = { id = other }\nmy_type = { id = my_instance kind = alpha }\n",
                ),
                (
                    "file:///alpha.txt",
                    "my_type = { id = unrelated }\n\nmy_type = { id = My_Instance kind = alpha }\n\
                     my_type = { id = other_instance }\n",
                ),
            ] {
                let parsed = parse_string(text, &state.string_table);
                info.index_file_with_path(
                    uri,
                    &parsed,
                    &state.string_table,
                    &rules,
                    "events/seed.txt",
                );
            }
        }

        let source = BackendGraphSource {
            backend: &backend,
            open: backend.prepare_graph_sites(&rules, &None),
        };
        let mut named: Vec<(String, String)> = source
            .instances_named("my_type", "mY_iNsTaNcE")
            .into_iter()
            .map(|entity| (entity.name, entity.file_uri))
            .collect();
        named.sort();
        assert_eq!(
            named,
            [
                ("MY_INSTANCE".to_string(), "file:///zeta.txt".to_string()),
                ("My_Instance".to_string(), "file:///alpha.txt".to_string()),
                ("my_instance".to_string(), "file:///mid.txt".to_string()),
            ]
        );
        assert!(source.instances_named("my_type", "absent").is_empty());
        assert!(
            source
                .instances_named("other_type", "my_instance")
                .is_empty()
        );

        let mut unrooted = request("my_type", 1);
        unrooted.max_nodes = 3;
        assert_matches_legacy("backend unrooted", &source, &unrooted);

        let req = rooted("my_type", "MY_instance");
        assert_matches_legacy("backend", &source, &req);
        let build = build_graph(&source, &req);
        assert_eq!(build.seed_total, 1);
        let node = &build.nodes[0];
        assert_eq!(node.id, "My_Instance");
        let location = node.location.as_ref().expect("a seed has a location");
        assert_eq!(location.filename, display("file:///alpha.txt"));
        assert_eq!(location.line, 3);

        let absent = build_graph(&source, &rooted("my_type", "absent"));
        assert!(absent.nodes.is_empty());
        assert_eq!(absent.seed_total, 0);
    }

    #[test]
    fn innermost_entity_matches_the_first_after_a_stable_sort() {
        fn instance(name: &str, start: (u32, u16), end: (u32, u16)) -> cwtools_info::TypeInstance {
            cwtools_info::TypeInstance {
                name: name.to_string(),
                location: cwtools_info::SourceLocation {
                    line: start.0,
                    col: start.1,
                    end,
                },
                primary_loc_key: None,
                required_loc_keys: Vec::new(),
            }
        }
        // Nested ranges, equal starts, equal ends, and full ties on every key.
        let outer = instance("outer", (1, 0), (20, 1));
        let inner = instance("inner", (5, 4), (9, 1));
        let inner_longer = instance("inner", (5, 4), (12, 1));
        let tie_a = instance("same", (5, 4), (9, 1));
        let tie_b = instance("same", (5, 4), (9, 1));
        let base: Vec<(&str, &cwtools_info::TypeInstance)> = vec![
            ("focus", &outer),
            ("focus", &inner_longer),
            ("idea", &inner),
            ("focus", &inner),
            ("focus", &tie_a),
            ("focus", &tie_b),
        ];
        for rotation in 0..base.len() {
            let mut entries = base.clone();
            entries.rotate_left(rotation);
            for reversed in [false, true] {
                if reversed {
                    entries.reverse();
                }
                let mut sorted = entries.clone();
                sorted.sort_by(innermost_first);
                let picked = entries.iter().copied().min_by(innermost_first);
                let expected = sorted.first().copied();
                assert_eq!(
                    picked.map(|(t, i)| (t, std::ptr::from_ref(i))),
                    expected.map(|(t, i)| (t, std::ptr::from_ref(i))),
                );
            }
        }
    }
}
