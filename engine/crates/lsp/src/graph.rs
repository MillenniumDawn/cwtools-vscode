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
    /// The names that a file uses: type, name and place.
    fn names_used_in_file(&self, file_uri: &str) -> Vec<(String, String, SourceLocation)>;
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
    /// Start from the definitions in this file, whatever their type.
    pub(crate) file: Option<String>,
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

    pub(crate) fn add_truncation_notice(&mut self, req: &GraphRequest) {
        if !self.truncated() {
            return;
        }
        let mut values = Vec::new();
        if self.omitted > 0 {
            let seeds = match &req.file {
                Some(_) => "definition(s) in the file".to_string(),
                None => format!("{} instance(s) matched", req.entity_type),
            };
            values.push(format!(
                "showing {} of {} nodes (cap {}); {} {seeds}",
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
    Existing(usize),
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
        if let Some(&idx) = self.by_id.get(&key) {
            return Slot::Existing(idx);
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
        let is_primary = match &req.file {
            Some(file) => entity.file_uri == *file,
            None => entity.type_name.eq_ignore_ascii_case(&req.entity_type),
        };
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
            is_primary,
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
    let mut seed_total = 0;
    let mut omitted_use_sites = 0;

    if let Some(file) = &req.file {
        let mut seeds = src.instances_in_file(file);
        seeds.sort_by(seed_order);
        seed_total = seeds.len();
        for entity in seeds {
            builder.push(entity, req, req.max_nodes);
        }
    } else {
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
                builder.push(entity, req, seed_budget);
            }
        }
    }
    let seeds = builder.nodes.len();
    if req.file.is_some() {
        add_used(src, req, &mut builder);
    }
    // A dependency can also be a caller. Walk its users only when reached as a caller.
    let mut outgoing_only: HashSet<_> = (seeds..builder.nodes.len()).collect();
    let mut queue: VecDeque<_> = (0..seeds).map(|idx| (idx, 0)).collect();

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
            // Borrowed from the file's owner index until it becomes a new node.
            let key = owner.name.to_ascii_lowercase();
            if let Some(&owner_idx) = builder.by_id.get(&key) {
                if builder.add_edge(owner_idx, idx) == EdgeResult::Full {
                    break 'walk;
                }
                if outgoing_only.remove(&owner_idx) {
                    queue.push_back((owner_idx, level + 1));
                }
                continue;
            }
            if !type_allowed(req, &owner.type_name) {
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

/// Add what the definitions of the file use, and what those use in turn. The walk goes from a
/// name to its users and finds none of these. Only the types that the file defines count, or
/// the events of a file would bring in every picture and idea.
fn add_used<S: GraphSource + ?Sized>(src: &S, req: &GraphRequest, builder: &mut GraphBuilder) {
    let types: HashSet<String> = builder
        .entities
        .iter()
        .map(|seed| &seed.type_name)
        .chain(&req.related_types)
        .cloned()
        .collect();
    // By file, what each definition in it uses.
    let mut files: HashMap<String, HashMap<String, Vec<(String, String)>>> = HashMap::new();
    let mut level = 0..0;
    for _ in 0..req.depth {
        level = level.end..builder.nodes.len();
        if level.is_empty() {
            return;
        }
        for user in level.clone() {
            let GraphEntity { name, file_uri, .. } = &builder.entities[user];
            let used_by = files.entry(file_uri.clone()).or_insert_with(|| {
                let owners = OwnerIndex::new(src.instances_in_file(file_uri));
                let mut used_by: HashMap<String, Vec<(String, String)>> = HashMap::new();
                for (type_name, name, site) in src.names_used_in_file(file_uri) {
                    if types.contains(&type_name)
                        && let Some(owner) = owners.innermost_owner(site)
                    {
                        let used = used_by.entry(owner.name.to_ascii_lowercase()).or_default();
                        used.push((type_name, name));
                    }
                }
                used_by
            });
            let used = used_by.get(&name.to_ascii_lowercase());
            for (type_name, name) in used.into_iter().flatten() {
                let Some(entity) = rooted_seed(src, type_name, name) else {
                    continue;
                };
                if let Slot::New(idx) | Slot::Existing(idx) =
                    builder.push(entity, req, req.max_nodes)
                    && builder.add_edge(user, idx) == EdgeResult::Full
                {
                    return;
                }
            }
        }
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
    open: crate::navigation::OpenUses,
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
            .instances_named(type_name, name)
            .into_iter()
            .map(|(file_uri, inst)| GraphEntity {
                type_name: type_name.to_string(),
                name: inst.name.clone(),
                file_uri: file_uri.to_string(),
                location: inst.location,
            })
            .collect()
    }

    fn use_sites(&self, type_name: &str, name: &str, limit: usize) -> GraphUseSites {
        let (sites, total) = {
            let info = self.backend.state.info_service.read();
            self.open.find(&info, type_name, name, limit)
        };
        let omitted = total - sites.len();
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

    fn names_used_in_file(&self, file_uri: &str) -> Vec<(String, String, SourceLocation)> {
        let info = self.backend.state.info_service.read();
        info.file_reference_sites(file_uri)
            .into_iter()
            .map(|used| (used.type_name, used.name, used.site.key))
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
            file: None,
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

    fn names_used_in_file(&self, _file_uri: &str) -> Vec<(String, String, SourceLocation)> {
        Vec::new()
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
            None | Some(Value::Null) => None,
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
        let file = match arguments.get(3) {
            None => None,
            Some(uri) => Some(
                uri.as_str()
                    .map(crate::paths::canonical_uri)
                    .ok_or_else(|| Error::invalid_params("getGraphData: file must be a URI"))?,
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
        // making a concurrent edit copy the entire index.
        let (entity_type, index) = {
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
            (resolved, Arc::downgrade(&info.type_index))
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
            file,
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
                open: self.open_uses(&ruleset, None),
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

        // A file may define nothing, which is no mistake in the request.
        if build.nodes.is_empty() && req.file.is_none() {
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

        build.add_truncation_notice(&req);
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
mod tests;
