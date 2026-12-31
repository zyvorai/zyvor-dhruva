// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! What depends on what, worked out from owner references and object
//! references in a set of objects.
//!
//! Nothing here reads a cluster. Only names are kept: no field value other than
//! a referenced object's name reaches the output. A map with no dependents is
//! not proof that a change is safe: names in environment values, arguments,
//! configuration files and custom resources are not followed.

#[cfg(feature = "cli")]
mod cli;
mod refs;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::{json, Value};

#[cfg(feature = "cli")]
pub use cli::{run, Args};

/// An object in the map. The version of its `apiVersion` is left out, as it
/// does not change which object is meant.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Node {
    pub kind: String,
    /// Empty for cluster-scoped objects.
    pub namespace: String,
    pub name: String,
    /// Empty for the core group.
    pub group: String,
}

impl Node {
    fn new(group: &str, kind: &str, namespace: &str, name: &str) -> Self {
        Self {
            group: group.into(),
            kind: kind.into(),
            namespace: namespace.into(),
            name: name.into(),
        }
    }

    /// Whether `text` names this object: `Kind/namespace/name`, or `Kind/name`
    /// for a cluster-scoped one. `Kind.group` picks between equal kinds.
    fn is_called(&self, text: &str) -> bool {
        let Some((kind, rest)) = text.split_once('/') else {
            return false;
        };
        let (kind, group) = match kind.split_once('.') {
            Some((kind, group)) => (kind, Some(group)),
            None => (kind, None),
        };
        let (namespace, name) = rest.split_once('/').unwrap_or(("", rest));
        kind.eq_ignore_ascii_case(&self.kind)
            && group.is_none_or(|g| g == self.group)
            && namespace == self.namespace
            && name == self.name
    }
}

impl std::fmt::Display for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.namespace.is_empty() {
            write!(f, "{}/{}", self.kind, self.name)
        } else {
            write!(f, "{}/{}/{}", self.kind, self.namespace, self.name)
        }
    }
}

/// `from` depends on `to`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge {
    pub from: Node,
    pub to: Node,
    /// The field the edge was read from.
    pub via: &'static str,
    /// The reference is marked `optional`, so `from` starts without `to`.
    pub optional: bool,
}

/// One object reached from the one asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub node: Node,
    /// How many edges away, from 1.
    pub depth: usize,
    /// The edge that leads here, on one shortest path.
    pub edge: Edge,
}

#[derive(Debug, Clone, Default)]
pub struct Graph {
    /// `true` for objects that are in the input.
    nodes: BTreeMap<Node, bool>,
    edges: BTreeSet<Edge>,
}

impl Graph {
    /// Objects without `apiVersion`, `kind` and `metadata.name` are ignored.
    /// Namespaces must already be filled in, as [`crate::plan::Manifests`]
    /// does.
    pub fn build(objects: &[Value]) -> Self {
        let mut graph = Self::default();
        for (node, edge) in refs::edges(objects) {
            graph.nodes.insert(node, true);
            graph.edges.extend(edge);
        }
        for edge in &graph.edges {
            graph.nodes.entry(edge.to.clone()).or_insert(false);
        }
        graph
    }

    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.nodes.keys()
    }

    pub fn edges(&self) -> impl Iterator<Item = &Edge> {
        self.edges.iter()
    }

    /// Referenced but not in the input. It may still exist in the cluster.
    pub fn absent(&self) -> impl Iterator<Item = &Node> {
        self.nodes.iter().filter(|(_, here)| !**here).map(|n| n.0)
    }

    /// The objects `text` may mean; more than one if their groups differ.
    pub fn find(&self, text: &str) -> Vec<&Node> {
        self.nodes().filter(|n| n.is_called(text)).collect()
    }

    /// Everything that depends on `node`, directly or through others: what a
    /// change or deletion of it may reach. Nearest first.
    pub fn impact(&self, node: &Node) -> Vec<Step> {
        self.walk(node, |e| (&e.to, &e.from))
    }

    /// Everything `node` depends on. Nearest first.
    pub fn dependencies(&self, node: &Node) -> Vec<Step> {
        self.walk(node, |e| (&e.from, &e.to))
    }

    fn walk(&self, start: &Node, ends: fn(&Edge) -> (&Node, &Node)) -> Vec<Step> {
        let mut next: BTreeMap<&Node, Vec<(&Node, &Edge)>> = BTreeMap::new();
        for edge in &self.edges {
            let (here, there) = ends(edge);
            next.entry(here).or_default().push((there, edge));
        }
        // A required reference is shown before an optional one.
        for list in next.values_mut() {
            list.sort_by_key(|(there, edge)| (*there, edge.optional));
        }
        let mut seen = BTreeSet::from([start]);
        let mut queue = VecDeque::from([(start, 0)]);
        let mut out = Vec::new();
        while let Some((here, depth)) = queue.pop_front() {
            for &(there, edge) in next.get(here).into_iter().flatten() {
                if seen.insert(there) {
                    queue.push_back((there, depth + 1));
                    out.push(Step {
                        node: there.clone(),
                        depth: depth + 1,
                        edge: edge.clone(),
                    });
                }
            }
        }
        out
    }

    /// The whole map.
    pub fn to_json(&self) -> Value {
        let nodes: Vec<Value> = self
            .nodes
            .iter()
            .map(|(node, here)| {
                let mut out = node_json(node);
                out["inInput"] = (*here).into();
                out
            })
            .collect();
        let edges: Vec<Value> = self.edges.iter().map(edge_json).collect();
        json!({"nodes": nodes, "edges": edges})
    }
}

fn node_json(node: &Node) -> Value {
    json!({"group": node.group, "kind": node.kind,
        "namespace": node.namespace, "name": node.name})
}

fn edge_json(edge: &Edge) -> Value {
    json!({"from": node_json(&edge.from), "to": node_json(&edge.to),
        "via": edge.via, "optional": edge.optional})
}
