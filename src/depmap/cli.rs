// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! `zyvor-dhruva map`: files in, map out. No cluster is contacted.

use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

use serde_json::{json, Value};

use super::{edge_json, node_json, Graph, Node, Step};
use crate::plan::{Manifests, PlanOptions, MAX_SOURCE_BYTES};

#[derive(clap::Args)]
pub struct Args {
    /// YAML or JSON files, such as rendered manifests or the output of
    /// `kubectl get -o yaml`, which adds owner references. `-` is stdin.
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// Show what a change to this object may reach, as `Kind/namespace/name`,
    /// or `Kind/name` if cluster-scoped.
    #[arg(long, value_name = "OBJECT")]
    of: Option<String>,
    /// With `--of`, show what the object depends on instead.
    #[arg(long, requires = "of")]
    needs: bool,
    /// Namespace for objects that name none.
    #[arg(long, default_value = "default")]
    namespace: String,
    #[arg(long)]
    json: bool,
}

/// The text to print.
pub fn run(args: &Args) -> Result<String, Box<dyn std::error::Error>> {
    let mut sources = Vec::new();
    for path in &args.files {
        let reader: Box<dyn Read> = if path.as_os_str() == "-" {
            Box::new(std::io::stdin().lock())
        } else {
            Box::new(File::open(path).map_err(|e| format!("{}: {e}", path.display()))?)
        };
        // One byte over the limit is enough for the parser to refuse it.
        let mut text = String::new();
        reader
            .take(MAX_SOURCE_BYTES as u64 + 1)
            .read_to_string(&mut text)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        sources.push(text);
    }
    let options = PlanOptions {
        default_namespace: args.namespace.clone(),
        ..PlanOptions::default()
    };
    let sources: Vec<&str> = sources.iter().map(String::as_str).collect();
    let graph = Graph::build(Manifests::parse(&sources, &options)?.objects());
    let Some(wanted) = &args.of else {
        return Ok(if args.json {
            serde_json::to_string_pretty(&graph.to_json())? + "\n"
        } else {
            whole(&graph)
        });
    };
    let node = match graph.find(wanted).as_slice() {
        [node] => (*node).clone(),
        [] => return Err(format!("{wanted:?} is not in the map").into()),
        several => {
            let names: Vec<String> = several
                .iter()
                .map(|n| format!("{}.{}/{}/{}", n.kind, n.group, n.namespace, n.name))
                .collect();
            return Err(format!("{wanted:?} could be any of {}", names.join(", ")).into());
        }
    };
    let steps = if args.needs {
        graph.dependencies(&node)
    } else {
        graph.impact(&node)
    };
    Ok(if args.json {
        serde_json::to_string_pretty(&one_json(&graph, &node, args.needs, &steps))? + "\n"
    } else {
        one(&graph, &node, args.needs, &steps)
    })
}

fn absent(graph: &Graph, node: &Node) -> &'static str {
    if graph.nodes.get(node) == Some(&false) {
        "  [not in input]"
    } else {
        ""
    }
}

fn whole(graph: &Graph) -> String {
    let mut out = String::new();
    for edge in graph.edges() {
        let optional = if edge.optional { ", optional" } else { "" };
        let _ = writeln!(
            out,
            "{} -> {}  ({}{optional}){}",
            edge.from,
            edge.to,
            edge.via,
            absent(graph, &edge.to)
        );
    }
    let _ = writeln!(
        out,
        "{} objects, {} dependencies, {} referenced but not in input",
        graph.nodes.len(),
        graph.edges.len(),
        graph.absent().count()
    );
    out
}

fn one(graph: &Graph, node: &Node, needs: bool, steps: &[Step]) -> String {
    let title = if needs {
        "depends on"
    } else {
        "may be affected by a change to"
    };
    let mut out = if needs {
        format!("{node}{} {title}:\n", absent(graph, node))
    } else {
        format!("What {title} {node}{}:\n", absent(graph, node))
    };
    for step in steps {
        let optional = if step.edge.optional { ", optional" } else { "" };
        let through = if needs {
            &step.edge.from
        } else {
            &step.edge.to
        };
        let _ = writeln!(
            out,
            "  {}  {}{}  ({} {through}: {}{optional})",
            step.depth,
            step.node,
            absent(graph, &step.node),
            if needs { "from" } else { "uses" },
            step.edge.via,
        );
    }
    if steps.is_empty() {
        out.push_str("  nothing found; references the map does not follow may still exist\n");
    }
    out
}

fn one_json(graph: &Graph, node: &Node, needs: bool, steps: &[Step]) -> Value {
    let steps: Vec<Value> = steps
        .iter()
        .map(|s| {
            let mut out = node_json(&s.node);
            out["depth"] = s.depth.into();
            out["inInput"] = (graph.nodes.get(&s.node) == Some(&true)).into();
            out["edge"] = edge_json(&s.edge);
            out
        })
        .collect();
    json!({
        "object": node_json(node),
        "direction": if needs { "dependencies" } else { "impact" },
        "found": steps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Test {
        #[command(flatten)]
        args: Args,
    }

    fn call(yaml: &str, rest: &[&str]) -> Result<String, String> {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("in.yaml");
        std::fs::write(&file, yaml).unwrap();
        let mut line = vec!["map".to_string(), file.display().to_string()];
        line.extend(rest.iter().map(|s| s.to_string()));
        run(&Test::try_parse_from(line).unwrap().args).map_err(|e| e.to_string())
    }

    const YAML: &str = "
apiVersion: v1
kind: Secret
metadata: {name: db}
stringData: {password: hunter2-very-secret}
---
apiVersion: v1
kind: Pod
metadata: {name: web}
spec:
  containers:
    - name: c
      envFrom: [{secretRef: {name: db}}, {configMapRef: {name: gone}}]
";

    #[test]
    fn prints_the_map_without_values() {
        for rest in [
            vec![],
            vec!["--json"],
            vec!["--of", "secret/default/db"],
            vec!["--of", "Pod/default/web", "--needs", "--json"],
        ] {
            let out = call(YAML, &rest).unwrap();
            assert!(out.contains("web"), "{out}");
            assert!(!out.contains("hunter2"), "{out}");
        }
        let out = call(YAML, &["--of", "Secret/default/db"]).unwrap();
        assert!(out.contains("1  Pod/default/web"), "{out}");
        let out = call(YAML, &["--of", "Pod/default/web", "--needs"]).unwrap();
        assert!(
            out.contains("ConfigMap/default/gone  [not in input]"),
            "{out}"
        );
    }

    #[test]
    fn unknown_objects_and_bad_files_are_refused() {
        assert!(call(YAML, &["--of", "Secret/other/db"]).is_err());
        let error = call("a: [hunter2", &[]).unwrap_err();
        assert!(!error.contains("hunter2"), "{error}");
    }
}
