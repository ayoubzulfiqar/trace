# Infrastructure & config awareness

Enabled via `.trace/config.toml`:

```toml
[infra]
enabled = false
```

When enabled, `trace` scans infrastructure files alongside your source graph using lightweight offline parsers (no extra external dependencies):

| File / pattern | Node type(s) | Extracted details |
|---|---|---|
| `Dockerfile`, `*.Dockerfile` | `ContainerImage`, `ContainerConfig` | `FROM`, `COPY`, `ENV`, `RUN`, `EXPOSE` |
| Kubernetes YAML (`k8s/`, `manifests/`, or `apiVersion:` + `kind:`) | `K8sResource` | `Deployment`, `Service`, `ConfigMap`, `Secret`, `Ingress`, `CronJob` (`name`, `namespace`, `image`, `mounts`) |
| Terraform (`.tf`, `.hcl`) | `provisions` edges | `resource` → `provider` / `module` links |
| `.github/workflows/*.yml`, `.gitlab-ci.yml`, `Jenkinsfile` | `Pipeline` | Stages/jobs and container image dependencies |
| `openapi.{yml,yaml,json}`, `*.graphql` | `Endpoint`, `Schema` | Paths/queries linked to code route handlers |

## Edge types

- `exposes` — Service → Deployment / Endpoint
- `mounts` — Deployment → ConfigMap / Secret
- `depends_on` — ContainerConfig / Deployment / Pipeline → ContainerImage
- `provisions` — Terraform resource → provider / module
- `routes_to` — Endpoint → handler function

## MCP tools

- `list_infra()` — returns all infrastructure nodes and edges.
- `get_infra_impact(file)` — returns infrastructure nodes (Deployment, Service, ContainerConfig, Endpoint) affected by changing `file`.
- `find_service_endpoint(path)` — returns the exposing service, endpoint, handler file, and line for an HTTP path.

When `[infra] enabled = true`, `get_task_context` automatically includes matching infra nodes whenever `task_description` mentions infrastructure/service keywords (e.g. `deployment`, `service`, `endpoint`, `route`, `docker`, `kubernetes`, `terraform`, `pipeline`).
