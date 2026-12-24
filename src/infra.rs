//! Phase 3: Infrastructure & config awareness (opt-in via `[infra] enabled = true`).
//!
//! Lightweight deterministic parsers (zero extra dependencies) for:
//! - Dockerfile (`ContainerImage`, `ContainerConfig`)
//! - Kubernetes YAML (`K8sResource`: Deployment, Service, ConfigMap, Secret, Ingress, CronJob)
//! - Terraform (`.tf`/`.hcl` `provisions` edges from `resource` to `provider`/`module`)
//! - CI/CD pipelines (`.github/workflows/*.yml`, `.gitlab-ci.yml`, `Jenkinsfile` -> `Pipeline`)
//! - OpenAPI / GraphQL schemas (`Endpoint`, `Schema`)

use crate::config::TraceConfig;
use crate::model::normalize_rel;
use crate::structural::StructuralGraph;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InfraNode {
    pub id: String,
    pub node_type: String, // ContainerImage | ContainerConfig | K8sResource | Pipeline | Endpoint | Schema
    pub name: String,
    pub file: String,
    pub line: usize,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InfraEdge {
    pub from: String,
    pub to: String,
    pub edge_type: String, // exposes | mounts | depends_on | provisions | routes_to
    pub file: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InfraGraph {
    pub nodes: Vec<InfraNode>,
    pub edges: Vec<InfraEdge>,
}

const INFRA_KEYWORDS: &[&str] = &[
    "docker",
    "dockerfile",
    "container",
    "image",
    "k8s",
    "kubernetes",
    "deployment",
    "service",
    "configmap",
    "secret",
    "ingress",
    "cronjob",
    "endpoint",
    "route",
    "api",
    "openapi",
    "graphql",
    "terraform",
    "infra",
    "pipeline",
    "workflow",
    "ci",
];

pub fn mentions_infra(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .any(|tok| INFRA_KEYWORDS.contains(&tok))
}

pub fn require_enabled(root: &Path) -> Result<(), String> {
    let cfg = TraceConfig::load(root)?;
    if !cfg.infra.enabled {
        return Err(
            "infrastructure awareness is disabled; set `[infra] enabled = true` in .trace/config.toml"
                .to_string(),
        );
    }
    Ok(())
}

/// Walk `root` and parse supported infrastructure/config files, linking them
/// against code routes already present in `code_graph`.
pub fn scan_infra(root: &Path, code_graph: &StructuralGraph) -> InfraGraph {
    let mut ig = InfraGraph::default();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !matches!(name.as_ref(), ".git" | ".trace" | "node_modules" | "target")
        })
        .build();

    let mut k8s_services: Vec<(String, String, String)> = Vec::new(); // (id, selector_or_name, file)
    let mut k8s_deployments: Vec<(String, String, String)> = Vec::new(); // (id, name, image)

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let abs = entry.path();
        let Ok(rel_p) = abs.strip_prefix(root) else {
            continue;
        };
        let rel = normalize_rel(&rel_p.to_string_lossy());
        let fname = entry.file_name().to_string_lossy().to_string();
        let Ok(content) = std::fs::read_to_string(abs) else {
            continue;
        };

        if fname == "Dockerfile" || fname.starts_with("Dockerfile.") || fname.ends_with(".Dockerfile") {
            parse_dockerfile(&rel, &content, &mut ig);
        } else if fname == "Jenkinsfile"
            || rel.starts_with(".github/workflows/")
                && (rel.ends_with(".yml") || rel.ends_with(".yaml"))
            || fname == ".gitlab-ci.yml"
        {
            parse_pipeline(&rel, &fname, &content, &mut ig);
        } else if rel.ends_with(".tf") || rel.ends_with(".hcl") {
            parse_terraform_edges(&rel, &content, &mut ig);
        } else if fname.ends_with(".graphql") || fname.ends_with(".gql") {
            parse_graphql(&rel, &content, &mut ig);
        } else if (fname.contains("openapi") || fname.contains("swagger"))
            && (rel.ends_with(".yml") || rel.ends_with(".yaml") || rel.ends_with(".json"))
        {
            parse_openapi(&rel, &content, code_graph, &mut ig);
        } else if (rel.ends_with(".yml") || rel.ends_with(".yaml"))
            && (rel.contains("k8s/")
                || rel.contains("manifests/")
                || (content.contains("apiVersion:") && content.contains("kind:")))
        {
            parse_k8s_yaml(&rel, &content, &mut ig, &mut k8s_services, &mut k8s_deployments);
        }
    }

    // Link K8s Service -> Deployment via matching selector/name (`exposes`).
    for (svc_id, selector, svc_file) in &k8s_services {
        for (dep_id, dep_name, _) in &k8s_deployments {
            if dep_name == selector || dep_name.contains(selector) || selector.contains(dep_name) {
                ig.edges.push(InfraEdge {
                    from: svc_id.clone(),
                    to: dep_id.clone(),
                    edge_type: "exposes".to_string(),
                    file: svc_file.clone(),
                });
            }
        }
    }

    // Link code HTTP routes directly to OpenAPI endpoints or K8s deployments.
    for route in code_graph.routes() {
        let ep_id = format!("endpoint:{}:{}", route.method, route.path);
        let exists = ig.nodes.iter().any(|n| n.id == ep_id);
        if !exists {
            let mut attrs = BTreeMap::new();
            attrs.insert("method".into(), route.method.clone());
            attrs.insert("path".into(), route.path.clone());
            attrs.insert("handler".into(), route.handler.clone());
            attrs.insert("handler_file".into(), route.file.to_string());
            attrs.insert("handler_line".into(), route.line.to_string());
            ig.nodes.push(InfraNode {
                id: ep_id.clone(),
                node_type: "Endpoint".to_string(),
                name: format!("{} {}", route.method, route.path),
                file: route.file.to_string(),
                line: route.line,
                attrs,
            });
        }
        ig.edges.push(InfraEdge {
            from: ep_id.clone(),
            to: format!("handler:{}:{}", route.file, route.handler),
            edge_type: "routes_to".to_string(),
            file: route.file.to_string(),
        });
        for (svc_id, _, svc_file) in &k8s_services {
            ig.edges.push(InfraEdge {
                from: svc_id.clone(),
                to: ep_id.clone(),
                edge_type: "exposes".to_string(),
                file: svc_file.clone(),
            });
        }
    }

    ig
}

fn parse_dockerfile(rel: &str, content: &str, ig: &mut InfraGraph) {
    let cfg_id = format!("container_cfg:{rel}");
    let mut copied = Vec::new();
    let mut envs = Vec::new();
    let mut exposes = Vec::new();
    let mut runs = Vec::new();

    for (idx, raw) in content.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line_no = idx + 1;
        if let Some(rest) = line.strip_prefix("FROM ") {
            let image = rest.split_whitespace().next().unwrap_or(rest).to_string();
            let img_id = format!("image:{image}");
            ig.nodes.push(InfraNode {
                id: img_id.clone(),
                node_type: "ContainerImage".to_string(),
                name: image,
                file: rel.to_string(),
                line: line_no,
                attrs: BTreeMap::new(),
            });
            ig.edges.push(InfraEdge {
                from: cfg_id.clone(),
                to: img_id,
                edge_type: "depends_on".to_string(),
                file: rel.to_string(),
            });
        } else if let Some(rest) = line.strip_prefix("COPY ") {
            copied.push(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("ENV ") {
            envs.push(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("EXPOSE ") {
            exposes.push(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("RUN ") {
            runs.push(rest.trim().to_string());
        }
    }

    let mut attrs = BTreeMap::new();
    if !copied.is_empty() {
        attrs.insert("copy".into(), copied.join("; "));
    }
    if !envs.is_empty() {
        attrs.insert("env".into(), envs.join("; "));
    }
    if !exposes.is_empty() {
        attrs.insert("expose".into(), exposes.join(", "));
    }
    if !runs.is_empty() {
        attrs.insert("run_count".into(), runs.len().to_string());
    }
    ig.nodes.push(InfraNode {
        id: cfg_id,
        node_type: "ContainerConfig".to_string(),
        name: rel.to_string(),
        file: rel.to_string(),
        line: 1,
        attrs,
    });
}

fn parse_k8s_yaml(
    rel: &str,
    content: &str,
    ig: &mut InfraGraph,
    services: &mut Vec<(String, String, String)>,
    deployments: &mut Vec<(String, String, String)>,
) {
    let mut doc_line = 1usize;
    let mut cur_lines: Vec<String> = Vec::new();
    let flush = |lines: &[String],
                 start_line: usize,
                 ig: &mut InfraGraph,
                 services: &mut Vec<(String, String, String)>,
                 deployments: &mut Vec<(String, String, String)>| {
        let doc = lines.join("\n");
        let Ok(val) = serde_yaml::from_str::<serde_yaml::Value>(&doc) else {
            return;
        };
        let Some(kind) = val.get("kind").and_then(|v| v.as_str()) else {
            return;
        };
        if !matches!(
            kind,
            "Deployment" | "Service" | "ConfigMap" | "Secret" | "Ingress" | "CronJob"
        ) {
            return;
        }
        let name = val
            .get("metadata")
            .and_then(|m| m.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("unnamed")
            .to_string();
        let namespace = val
            .get("metadata")
            .and_then(|m| m.get("namespace"))
            .and_then(|v| v.as_str())
            .unwrap_or("default")
            .to_string();
        let id = format!("k8s:{kind}:{name}");
        let mut attrs = BTreeMap::new();
        attrs.insert("kind".into(), kind.to_string());
        attrs.insert("namespace".into(), namespace);

        if kind == "Deployment" {
            let mut image = String::new();
            let mut mounts = Vec::new();
            if let Some(containers) = val
                .get("spec")
                .and_then(|v| v.get("template"))
                .and_then(|v| v.get("spec"))
                .and_then(|v| v.get("containers"))
                .and_then(|v| v.as_sequence())
            {
                for c in containers {
                    if let Some(img) = c.get("image").and_then(|v| v.as_str()) {
                        image = img.to_string();
                        attrs.insert("image".into(), img.to_string());
                        ig.edges.push(InfraEdge {
                            from: id.clone(),
                            to: format!("image:{img}"),
                            edge_type: "depends_on".to_string(),
                            file: rel.to_string(),
                        });
                    }
                    if let Some(vms) = c.get("volumeMounts").and_then(|v| v.as_sequence()) {
                        for vm in vms {
                            if let Some(vname) = vm.get("name").and_then(|v| v.as_str()) {
                                mounts.push(vname.to_string());
                            }
                        }
                    }
                }
            }
            if let Some(volumes) = val
                .get("spec")
                .and_then(|v| v.get("template"))
                .and_then(|v| v.get("spec"))
                .and_then(|v| v.get("volumes"))
                .and_then(|v| v.as_sequence())
            {
                for vol in volumes {
                    if let Some(cm) = vol
                        .get("configMap")
                        .and_then(|c| c.get("name"))
                        .and_then(|v| v.as_str())
                    {
                        mounts.push(cm.to_string());
                        ig.edges.push(InfraEdge {
                            from: id.clone(),
                            to: format!("k8s:ConfigMap:{cm}"),
                            edge_type: "mounts".to_string(),
                            file: rel.to_string(),
                        });
                    }
                    if let Some(sec) = vol
                        .get("secret")
                        .and_then(|s| s.get("secretName"))
                        .and_then(|v| v.as_str())
                    {
                        mounts.push(sec.to_string());
                        ig.edges.push(InfraEdge {
                            from: id.clone(),
                            to: format!("k8s:Secret:{sec}"),
                            edge_type: "mounts".to_string(),
                            file: rel.to_string(),
                        });
                    }
                }
            }
            if !mounts.is_empty() {
                attrs.insert("mounts".into(), mounts.join(", "));
            }
            deployments.push((id.clone(), name.clone(), image));
        } else if kind == "Service" {
            let selector = val
                .get("spec")
                .and_then(|v| v.get("selector"))
                .and_then(|v| v.get("app"))
                .and_then(|v| v.as_str())
                .unwrap_or(&name)
                .to_string();
            attrs.insert("selector".into(), selector.clone());
            services.push((id.clone(), selector, rel.to_string()));
        }

        ig.nodes.push(InfraNode {
            id,
            node_type: "K8sResource".to_string(),
            name,
            file: rel.to_string(),
            line: start_line,
            attrs,
        });
    };

    for (idx, line) in content.lines().enumerate() {
        if line.trim() == "---" {
            if !cur_lines.is_empty() {
                flush(&cur_lines, doc_line, ig, services, deployments);
                cur_lines.clear();
            }
            doc_line = idx + 2;
        } else {
            cur_lines.push(line.to_string());
        }
    }
    if !cur_lines.is_empty() {
        flush(&cur_lines, doc_line, ig, services, deployments);
    }
}

fn parse_terraform_edges(rel: &str, content: &str, ig: &mut InfraGraph) {
    let mut current_res: Option<String> = None;
    for raw in content.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("resource ") {
            let parts: Vec<&str> = rest.split('"').filter(|p| !p.trim().is_empty() && !p.trim().starts_with('{')).collect();
            if parts.len() >= 2 {
                current_res = Some(format!("tf:{}.{}", parts[0].trim(), parts[1].trim()));
            }
        } else if line == "}" {
            current_res = None;
        } else if let Some(ref res_id) = current_res {
            if let Some(val) = line.strip_prefix("provider").and_then(|r| r.split('=').nth(1)) {
                let prov = val.trim().trim_matches('"');
                if !prov.is_empty() {
                    ig.edges.push(InfraEdge {
                        from: res_id.clone(),
                        to: format!("tf:provider.{prov}"),
                        edge_type: "provisions".to_string(),
                        file: rel.to_string(),
                    });
                }
            }
            if line.contains("module.") {
                if let Some(idx) = line.find("module.") {
                    let mod_name: String = line[idx + 7..]
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                        .collect();
                    if !mod_name.is_empty() {
                        ig.edges.push(InfraEdge {
                            from: res_id.clone(),
                            to: format!("tf:module.{mod_name}"),
                            edge_type: "provisions".to_string(),
                            file: rel.to_string(),
                        });
                    }
                }
            }
        }
    }
}

fn parse_pipeline(rel: &str, fname: &str, content: &str, ig: &mut InfraGraph) {
    let pid = format!("pipeline:{rel}");
    let mut attrs = BTreeMap::new();
    let mut stages = Vec::new();
    if fname == "Jenkinsfile" {
        for line in content.lines() {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("stage(") {
                let s = rest.trim_matches(['\'', '"', ')', '{', ' ']);
                if !s.is_empty() {
                    stages.push(s.to_string());
                }
            }
        }
    } else if let Ok(val) = serde_yaml::from_str::<serde_yaml::Value>(content) {
        if let Some(jobs) = val.get("jobs").and_then(|j| j.as_mapping()) {
            for (k, v) in jobs {
                if let Some(jname) = k.as_str() {
                    stages.push(jname.to_string());
                    if let Some(container) = v.get("container").and_then(|c| c.as_str()) {
                        ig.edges.push(InfraEdge {
                            from: pid.clone(),
                            to: format!("image:{container}"),
                            edge_type: "depends_on".to_string(),
                            file: rel.to_string(),
                        });
                    }
                }
            }
        } else if let Some(s) = val.get("stages").and_then(|s| s.as_sequence()) {
            for item in s {
                if let Some(name) = item.as_str() {
                    stages.push(name.to_string());
                }
            }
        }
    }
    if !stages.is_empty() {
        attrs.insert("stages".into(), stages.join(", "));
    }
    ig.nodes.push(InfraNode {
        id: pid,
        node_type: "Pipeline".to_string(),
        name: rel.to_string(),
        file: rel.to_string(),
        line: 1,
        attrs,
    });
}

fn parse_graphql(rel: &str, content: &str, ig: &mut InfraGraph) {
    let mut in_query = false;
    for (idx, raw) in content.lines().enumerate() {
        let t = raw.trim();
        if t.starts_with("type Query") || t.starts_with("type Mutation") {
            in_query = true;
            ig.nodes.push(InfraNode {
                id: format!("schema:{rel}:{}", t.split_whitespace().nth(1).unwrap_or("Schema")),
                node_type: "Schema".to_string(),
                name: t.trim_end_matches('{').trim().to_string(),
                file: rel.to_string(),
                line: idx + 1,
                attrs: BTreeMap::new(),
            });
        } else if t == "}" {
            in_query = false;
        } else if in_query && !t.is_empty() && !t.starts_with('#') {
            if let Some(field) = t.split(['(', ':']).next() {
                let name = field.trim();
                if !name.is_empty() {
                    ig.nodes.push(InfraNode {
                        id: format!("endpoint:GRAPHQL:/{name}"),
                        node_type: "Endpoint".to_string(),
                        name: format!("GRAPHQL {name}"),
                        file: rel.to_string(),
                        line: idx + 1,
                        attrs: BTreeMap::new(),
                    });
                }
            }
        }
    }
}

fn parse_openapi(rel: &str, content: &str, code_graph: &StructuralGraph, ig: &mut InfraGraph) {
    let val: serde_yaml::Value = if rel.ends_with(".json") {
        match serde_json::from_str(content) {
            Ok(v) => v,
            Err(_) => return,
        }
    } else {
        match serde_yaml::from_str(content) {
            Ok(v) => v,
            Err(_) => return,
        }
    };
    let Some(paths) = val.get("paths").and_then(|p| p.as_mapping()) else {
        return;
    };
    for (k, methods) in paths {
        let Some(path_str) = k.as_str() else {
            continue;
        };
        if let Some(map) = methods.as_mapping() {
            for (mk, _) in map {
                let Some(method) = mk.as_str() else {
                    continue;
                };
                let upper = method.to_ascii_uppercase();
                let ep_id = format!("endpoint:{upper}:{path_str}");
                let mut attrs = BTreeMap::new();
                attrs.insert("method".into(), upper.clone());
                attrs.insert("path".into(), path_str.to_string());
                if let Some(route) = code_graph.routes().find(|r| r.path == path_str) {
                    attrs.insert("handler".into(), route.handler.clone());
                    attrs.insert("handler_file".into(), route.file.to_string());
                    attrs.insert("handler_line".into(), route.line.to_string());
                    ig.edges.push(InfraEdge {
                        from: ep_id.clone(),
                        to: format!("handler:{}:{}", route.file, route.handler),
                        edge_type: "routes_to".to_string(),
                        file: rel.to_string(),
                    });
                }
                ig.nodes.push(InfraNode {
                    id: ep_id,
                    node_type: "Endpoint".to_string(),
                    name: format!("{upper} {path_str}"),
                    file: rel.to_string(),
                    line: 1,
                    attrs,
                });
            }
        }
    }
}

/// Find infrastructure nodes impacted by a change to `file`.
pub fn get_infra_impact(root: &Path, code_graph: &StructuralGraph, file: &str) -> InfraGraph {
    let ig = scan_infra(root, code_graph);
    let norm = normalize_rel(file);
    let mut impacted_ids: HashSet<String> = HashSet::new();

    for n in &ig.nodes {
        if n.file == norm
            || n.attrs.get("handler_file").is_some_and(|hf| hf == &norm)
            || n.attrs.get("copy").is_some_and(|c| c.contains(&norm))
        {
            impacted_ids.insert(n.id.clone());
        }
    }
    // Any container config / deployment / service connected to an impacted node.
    for _ in 0..3 {
        let mut added = false;
        for e in &ig.edges {
            if impacted_ids.contains(&e.to) && impacted_ids.insert(e.from.clone()) {
                added = true;
            }
            if impacted_ids.contains(&e.from) && impacted_ids.insert(e.to.clone()) {
                added = true;
            }
        }
        // Also connect any K8s Deployment/Service when a source file exists alongside a Dockerfile.
        if ig.nodes.iter().any(|n| n.node_type == "Endpoint" && n.attrs.get("handler_file").is_some_and(|hf| hf == &norm)) {
            for n in &ig.nodes {
                if matches!(n.node_type.as_str(), "K8sResource" | "ContainerConfig" | "ContainerImage")
                    && impacted_ids.insert(n.id.clone())
                {
                    added = true;
                }
            }
        }
        if !added {
            break;
        }
    }

    let nodes = ig
        .nodes
        .into_iter()
        .filter(|n| impacted_ids.contains(&n.id))
        .collect();
    let edges = ig
        .edges
        .into_iter()
        .filter(|e| impacted_ids.contains(&e.from) || impacted_ids.contains(&e.to))
        .collect();
    InfraGraph { nodes, edges }
}

/// Find the service, endpoint, handler file, and line exposing `path`.
pub fn find_service_endpoint(
    root: &Path,
    code_graph: &StructuralGraph,
    path: &str,
) -> serde_json::Value {
    let ig = scan_infra(root, code_graph);
    let needle = path.trim();
    let endpoints: Vec<&InfraNode> = ig
        .nodes
        .iter()
        .filter(|n| {
            n.node_type == "Endpoint"
                && (n.attrs.get("path").is_some_and(|p| p == needle || p.contains(needle))
                    || n.name.contains(needle))
        })
        .collect();
    let services: Vec<&InfraNode> = ig
        .nodes
        .iter()
        .filter(|n| {
            n.node_type == "K8sResource"
                && n.attrs.get("kind").is_some_and(|k| k == "Service")
        })
        .collect();

    let matches: Vec<serde_json::Value> = endpoints
        .into_iter()
        .map(|ep| {
            let service_name = services.first().map(|s| s.name.as_str()).unwrap_or("local");
            let file = ep
                .attrs
                .get("handler_file")
                .cloned()
                .unwrap_or_else(|| ep.file.clone());
            let line = ep
                .attrs
                .get("handler_line")
                .and_then(|l| l.parse::<usize>().ok())
                .unwrap_or(ep.line);
            serde_json::json!({
                "service": service_name,
                "endpoint": ep.name,
                "method": ep.attrs.get("method"),
                "path": ep.attrs.get("path"),
                "handler": ep.attrs.get("handler"),
                "file": file,
                "line": line,
            })
        })
        .collect();
    serde_json::json!({
        "query": needle,
        "total": matches.len(),
        "endpoints": matches,
    })
}
