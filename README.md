# kubectl for Dekopon

New setup? [List pods in `work` offline](examples/pods/README.md) with a synthetic
broker identity, a destination-bound `signedJwt` login and namespace RBAC.

Start a cluster investigation with the same commands you would use at a terminal.

```console
kubectl config get-contexts
kubectl get pods -n work
kubectl describe pod api -n work
kubectl logs api -n work --previous
kubectl events -n work --for pod/api --types Warning
kubectl auth can-i get pods --subresource=log -n work
kubectl explain pod.spec.containers
kubectl top pod --sort-by=memory -n work
kubectl top node
kubectl logs api -f -c app -n work
kubectl get pods -w -l app=api -n work
kubectl get pods -w -o custom-columns=NAME:.metadata.name,PHASE:.status.phase -n work
kubectl get pods --watch-only -n work
kubectl rollout status deployment/api --timeout=30s -n work
kubectl rollout status deployment/api --watch=false -n work
kubectl rollout history deployment/api --revision=2 -n work
```

Set the provider's `contexts` to the clusters the operator wants to offer.

```yaml
contexts:
  east:
    server: https://kubernetes.example.test
    about: Integration cluster
```

With multiple contexts, add `--context east`. The default namespace is `default`.
The broker supplies the login. Keep credentials and kubeconfig files out of settings.

## Scope the grants

This is the first part of a full kubectl. Grant each capability independently.
The operator's policy and the cluster's roles determine what the caller can see,
including sensitive values in objects and logs. Grant access to Secrets with care.

| Capability | Requests |
| --- | --- |
| `kubectl.get` | GET for discovery, objects, events, schemas, metrics, rollout reads, watches, version and raw paths. Listing contexts is local. |
| `kubectl.logs` | GET for discovery, workload and pod selection, pod watches and log snapshots. Includes raw pod log paths. |
| `kubectl.can-i` | Two discovery GETs and one SelfSubjectAccessReview POST. |
| `kubectl.change`, `kubectl.delete`, `kubectl.exec` | Reserved for future, separate grants. |

For a caller investigating pods and deployments in `work` on `east`, restrict the
HTTP grant to GET on `kubernetes.example.test`. Use the following scope on its
login binding. Use a separate binding for each granted capability. Omit the
deployment prefix if the caller needs just pods and events.

```yaml
allowedHosts: [kubernetes.example.test]
allowedMethods: [GET]
allowQuery: true
allowedPaths:
  - {match: exact, path: /api}
  - {match: exact, path: /apis}
  - {match: exact, path: /version}
  - {match: segmentPrefix, path: /api/v1/namespaces/work/pods}
  - {match: segmentPrefix, path: /api/v1/namespaces/work/events}
  - {match: segmentPrefix, path: /apis/apps/v1/namespaces/work/deployments}
```

Add a prefix for each additional resource, such as
`/apis/lab.test/v2/namespaces/work/lanterns` for an installed custom resource.
Keep discovery paths exact. A prefix on `/api` or `/apis` would also admit
other namespaces, `-A` lists and cluster-wide types, which this policy refuses.
Queries carry selectors, paging and log options. Use a broker that supports
queries on signed path prefixes. The component checks raw requests for log
and streaming paths before sending them. Raw watch and follow requests,
exec, attach, port forwarding and proxy connections remain closed.

These reads use `kubectl.get`. Add only the paths the caller needs to the
login binding and allow the same reads in the cluster.

- `explain TYPE[.FIELD...]` needs `/openapi/v3` and the selected document,
  such as `/openapi/v3/api/v1` or `/openapi/v3/apis/apps/v1`. Use
  `--api-version=apps/v1` to select a version and `--recursive` to expand fields.
- `top pod` reads a metrics list such as
  `/apis/metrics.k8s.io/v1beta1/namespaces/work/pods`. Use `--containers`
  for individual containers. Both `-A` and `top node` need cluster-wide
  access to the corresponding metrics list. Filter with `-l` and sort
  highest first with `--sort-by=cpu` or `--sort-by=memory`. If discovery
  reports no metrics service, try a context with the Metrics API installed.
- `rollout history` reads the workload and lists `replicasets` for Deployments or
  `controllerrevisions` for the other two in the same namespace under
  `/apis/apps/v1`. Omit `--revision` to list retained revisions.

Grant `kubectl.can-i` separately if desired. Its namespace is in the body,
so a path rule cannot restrict the question to `work`. Use **one binding**
for that login and capability, with GET and POST, the same host, and three
exact paths, `/api`, `/apis` and
`/apis/authorization.k8s.io/v1/selfsubjectaccessreviews`.

## Following and watching

Kubernetes [authorizes watch separately](https://kubernetes.io/docs/reference/access-authn-authz/authorization/#request-verbs-and-authorization).
These modes use existing grants. The provider does not change cluster roles.

- `logs -f` or `--follow` uses `kubectl.logs`. Allow get on `pods/log` and
  get and watch on pods, even with `-c`. Workload selection also needs get
  on the workload and list on pods. A label selector needs list on pods.
  A short pod watch paces each new log snapshot, including the final read
  when the selected container terminates. After a restart, follow reads
  the previous instance's retained logs and stops. Pod deletion or multiple
  restarts can make the final lines unavailable. The first snapshot respects
  `--tail`. Follow fixes the `--since` cutoff at command start, even if the
  first snapshot is empty. Later reads overlap the last timestamp and count
  repeated lines there. Use `--timestamps` to see the times. A lost overlap warns of a
  possible gap because [rotation](https://kubernetes.io/docs/concepts/cluster-administration/logging/#log-rotation)
  can discard lines. Omit `-f` for one snapshot or to use `--previous`.
- `get TYPE -w` or `--watch` uses `kubectl.get` and needs list and watch on
  one resource type. Each row gives the event, name and resource version.
  `-A` adds the namespace. `--watch-only` skips printing the initial list.
  Both modes keep label and field selectors. After [410 Gone](https://kubernetes.io/docs/reference/using-api/api-concepts/#410-gone-responses)
  the provider warns about missing history, prints new or changed versions
  as `SYNC` and resumes from the fresh list version. Omit watch flags to list once.
- `rollout status` uses `kubectl.get` and waits by default. Allow get and
  watch on the Deployment, StatefulSet or DaemonSet. Only pending work
  needs a watch. Use `--watch=false` for one read with get alone.
  Completion exits 0. Pending, paused and failed rollouts exit 1.

After a pod or workload watch expires, the provider reads the named object
again and [watches from current state](https://kubernetes.io/docs/reference/using-api/api-concepts/#semantics-for-watch).
This recovery uses get and watch and needs no additional list permission.

Each mode stops at **10 GETs or 55 seconds**, including discovery, selection,
every page, snapshots, status reads, watches and refreshes. Use a one-minute
allowance or shorten the window with `--timeout=15s` (positive s, m or h units).
Each watch requests at most 10 seconds, leaving at least one second to finish.
A slow in-flight request can still outlast the window. Output is written as
responses arrive and a buffering caller may show it all at the end.
At a local limit, follow and get exit 0 and an unfinished rollout exits 1.
Stderr gives a command to continue. If follow stops during the first snapshots,
it names up to ten unread pod/container pairs and counts the rest. Follow one
pod at a time or run the suggested command without `-f` and `--timeout`.
Each command selects again and may repeat or miss lines or changes.

## Request budgets

Set `maxRequests` and the login's injection budget for the complete command.
One discovery pass costs two requests to the aggregated v2 discovery endpoints.
Each list asks for 500 entries per page and follows up to ten pages.

| Command | Requests to allow |
| --- | ---: |
| `config get-contexts` | 0 |
| `version` or `get --raw PATH` | 1 |
| `api-resources` | 2 |
| `auth can-i` | 3 |
| One-shot `get` | 2 plus 1 per named object or 10 per listed type |
| `get` with a sorted or all-namespace server table | 2 plus up to 20 per listed type for cells and objects |
| `events` or `top` | 12 |
| `explain` | 4 |
| `rollout status --watch=false` | 3 |
| `logs -f`, `get -w`, `get --watch-only` or waiting `rollout status` | 10 total |
| `rollout history` | 13 |
| `describe` | 13 including the object's events |
| One-shot `logs POD` | 2 plus a pod lookup unless `-c` is set, then 1 per container |
| One-shot `logs -l LABELS` or `logs TYPE/NAME` for a workload | 2 plus 10 for pod selection, 1 for the workload if named, then 1 per selected container |

A tenth page with more results prints a warning. Narrow the request with
`-n`, `-l` or `--field-selector`. A lower broker limit aborts the command
and drops partial output. The broker's refusal is returned unchanged.
Logs default to the last 1,000 lines per container. Set `--tail` to change it.
When several pods match a named workload, logs prefer a running pod and
report the selected name. A one-shot selector reads **all** matching pods,
including those already opened by follow. For 12 single-container pods on
one page, allow 15 requests (two for discovery, one list and 12 log reads).

A rate limit exits 75. Check stderr for a server-supplied wait. A request
timeout exits 124. Earlier requests may have succeeded. Neither triggers a retry.

## Finding and formatting resources

`kubectl api-resources` lists preferred versions, scope and short names.
New custom resources work through discovery. `describe` prints the object
as YAML followed by events selected by UID. It omits managed fields and
the last-applied configuration. For Secrets it shows data keys and byte
counts. Explicit JSON, YAML and raw reads can still show the values.

One-shot normal and wide tables come from the API server. A plain list falls back
to name and age. Mixed lists qualify names by kind and API group.
For sorting or namespace columns the provider requests the companion
objects at the table's resource version when available.

```console
kubectl get pods,deployments -n work
kubectl get pods -l app=api --sort-by=.metadata.name -o wide -n work
kubectl get po -n work -o 'jsonpath={range .items[?(@.status.phase=="Running")]}{.metadata.name}{"\n"}{end}'
kubectl get pods -n work -o custom-columns=NAME:.metadata.name,PHASE:.status.phase
kubectl get pods -n work -o 'jsonpath={.items[*].metadata.labels.app\.kubernetes\.io/name}'
kubectl logs deployment/api -n work --since=15m --timestamps
```
