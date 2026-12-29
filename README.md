# kubectl for Dekopon

New setup? [List pods in `work` offline](examples/pods/README.md) with a synthetic
broker identity, a destination-bound `signedJwt` login and namespace RBAC.

Start a cluster investigation with the same commands you would use at a terminal.

```console
kubectl config get-contexts
kubectl get pods -n work
kubectl describe pod api -n work
kubectl logs api -n work --previous
kubectl logs api --tail=-1 -n work
kubectl get pod api -o yaml --show-managed-fields -n work
kubectl describe node/worker
kubectl events -n work --for pod/api --types Warning
kubectl auth can-i get pods --subresource=log -n work
kubectl explain pod.spec.containers
kubectl top pod --sort-by=memory -n work
kubectl top pod api --containers -n work
kubectl top node worker
kubectl logs api -f -c app -n work
kubectl get pods -w -l app=api -n work
kubectl get pods -w -o custom-columns=NAME:.metadata.name,PHASE:.status.phase -n work
kubectl get pods --watch-only -n work
kubectl rollout status deployment api --timeout=30s -n work
kubectl rollout status deployment/api --watch=false -n work
kubectl rollout history deployment/api --revision=2 -n work
```

Use `TYPE/NAME` or `TYPE NAME` with `describe`, `patch`, `scale` and every
`rollout` command.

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
| `kubectl.change` | GET and PATCH for diff, apply, patch, scale and rollout changes. |
| `kubectl.delete` | Discovery and selector GETs, then one DELETE per object. |
| `kubectl.exec` | Reserved for a future, separate grant. |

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
  `/apis/metrics.k8s.io/v1beta1/namespaces/work/pods`. `top pod NAME` reads
  one path below that list, such as `/apis/metrics.k8s.io/v1beta1/namespaces/work/pods/api`.
  A path prefix covers both. Kubernetes checks `get` for one object and `list`
  for the collection. Use `--containers` for individual containers.
  `top node NAME` reads one cluster-wide node metric. Use `-A` to list pods
  across namespaces. Filter lists with `-l` and sort highest first with
  `--sort-by=cpu` or `--sort-by=memory`. If discovery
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

## Preview, change and delete

```console
kubectl diff -f workload.yaml
kubectl apply -f workload.yaml --dry-run=server
kubectl apply -f workload.yaml
kubectl patch deployment api --type=merge -p '{"spec":{"replicas":2}}'
kubectl scale deployment api --replicas=3 --current-replicas=2
kubectl rollout restart deployment/api
kubectl rollout pause deployment/api
kubectl rollout resume deployment/api
kubectl rollout undo deployment/api
kubectl delete deployment api --dry-run=server
kubectl delete deployment -l app=api -n a --cascade=foreground --grace-period=30
kubectl delete -f workload.yaml
```

Use a read-only workspace grant for files, or pipe YAML or JSON to `-f -`.
Split inputs larger than 1 MiB. Use namespaced objects. Each document's
`metadata.namespace` must agree with an explicit `-n`. If absent, the provider
fills it from `-n` or `default`. In manifests and patches, unquoted YAML modes
such as `0400` are octal. Quoted values stay strings. Add `-n a` for the grant
below when the document omits its namespace.

Diff compares the live object to server-side apply in dry-run mode, ignoring
managed fields. Exit 0 means unchanged, 1 means different (including a new
object) and 2 means an error. Diff compares values before hiding the last-applied
annotation and Secret values on both sides. It shows Secret data keys and byte
counts. Other fields can still contain sensitive information. Apply uses
field manager `dekopon`. Review conflicting fields before using
`--force-conflicts` to take ownership. Patch also accepts `--type=strategic`
and `--type=json` with an operations array. Scale checks the current count
when supplied and sends the scale's resource version with the write.

Restart and undo work on the three workload kinds supported by history.
Undo restores the previous owned pod template or the one at `--to-revision=N`.
Pause and resume are for Deployments. Delete accepts several names or a
selector. It lists all pages first and conditions each deletion on the
listed UID. Narrow an incomplete selection. Cascading defaults to background,
with foreground and orphan available. Deletion returns on acceptance.

Changes persist unless previewed. Review the target and use operator grants
and agent instructions for confirmation. Ordered batches stop at failure.
Earlier writes can stand. The provider never retries a write. A missing preview
can be requested again. If a persistent write loses its reply, inspect the
object in the same context before deciding whether to retry.
A broker abort returns its own refusal and can discard partial
output, even after a successful write. Check all targets in that case.

### Bind one capability at a time

These examples give `operator` access to named resources in namespace `a`
on `https://kubernetes.example.test`. Keep that exact HTTPS origin in the
context, HTTP grant and destination-bound login. Cedar sees the host, not
the scheme or port. Restrict those at the binding. Use matching Kubernetes
roles. The login's method and path lists combine freely, so install the
matching Cedar policy too. It limits discovery to GET and pairs each method
with its allowed paths. Never grant a prefix on `/api` or `/apis`.
Each block works independently without `kubectl.get`.

#### Change

Use this login scope for `kubectl.change`. The example grants the Deployment
`api`, its scale, its revision list and the custom Lantern `red`.

```yaml
allowedHosts: [kubernetes.example.test]
allowedMethods: [GET, PATCH]
allowQuery: true
allowedPaths:
  - {match: exact, path: /api}
  - {match: exact, path: /apis}
  - {match: exact, path: /apis/apps/v1/namespaces/a/deployments/api}
  - {match: exact, path: /apis/apps/v1/namespaces/a/deployments/api/scale}
  - {match: exact, path: /apis/apps/v1/namespaces/a/replicasets}
  - {match: exact, path: /apis/lab.test/v2/namespaces/a/lanterns/red}
```

```cedar
@id("kubectl-change")
permit(principal == Dekopon::Principal::"operator",
       action == Dekopon::Action::"kubectl.change", resource == Dekopon::Provider::"kubectl");
@id("kubectl-change-requests")
forbid(principal, action == Dekopon::Action::"kubectl.change", resource)
when { context has request }
unless {
  context.request.url.host == "kubernetes.example.test" && (
    (context.request.method == "GET" &&
      ["/api", "/apis", "/apis/apps/v1/namespaces/a/replicasets"].contains(context.request.url.path)) ||
    (["GET", "PATCH"].contains(context.request.method) &&
      ["/apis/apps/v1/namespaces/a/deployments/api",
       "/apis/apps/v1/namespaces/a/deployments/api/scale",
       "/apis/lab.test/v2/namespaces/a/lanterns/red"].contains(context.request.url.path))
  )
};
```

#### Preview only

For preview alone use this narrower binding and policy **instead of** the
change example. Both diff and server dry-run apply use the same PATCH.
Force is excluded. Keep the query comparison exact, including order.

```yaml
allowedHosts: [kubernetes.example.test]
allowedMethods: [GET, PATCH]
allowQuery: true
allowedPaths:
  - {match: exact, path: /api}
  - {match: exact, path: /apis}
  - {match: exact, path: /apis/apps/v1/namespaces/a/deployments/api}
```

```cedar
@id("kubectl-preview")
permit(principal == Dekopon::Principal::"operator",
       action == Dekopon::Action::"kubectl.change", resource == Dekopon::Provider::"kubectl");
@id("kubectl-preview-requests")
forbid(principal, action == Dekopon::Action::"kubectl.change", resource)
when { context has request }
unless {
  context.request.url.host == "kubernetes.example.test" && (
    (context.request.method == "GET" &&
      ["/api", "/apis", "/apis/apps/v1/namespaces/a/deployments/api"].contains(context.request.url.path)) ||
    (context.request.method == "PATCH" &&
      context.request.url.path == "/apis/apps/v1/namespaces/a/deployments/api" &&
      context.request.url has query &&
      context.request.url.query == "dryRun=All&fieldManager=dekopon" &&
      context.request has headers && context.request.headers has "content-type" &&
      context.request.headers["content-type"] == "application/apply-patch+yaml")
  )
};
```

#### Delete

Use a separate `kubectl.delete` binding. The selector can list Deployments
in `a`. Only the two named Deployments can be deleted.

```yaml
allowedHosts: [kubernetes.example.test]
allowedMethods: [GET, DELETE]
allowQuery: true
allowedPaths:
  - {match: exact, path: /api}
  - {match: exact, path: /apis}
  - {match: exact, path: /apis/apps/v1/namespaces/a/deployments}
  - {match: exact, path: /apis/apps/v1/namespaces/a/deployments/api}
  - {match: exact, path: /apis/apps/v1/namespaces/a/deployments/worker}
```

```cedar
@id("kubectl-delete")
permit(principal == Dekopon::Principal::"operator",
       action == Dekopon::Action::"kubectl.delete", resource == Dekopon::Provider::"kubectl");
@id("kubectl-delete-requests")
forbid(principal, action == Dekopon::Action::"kubectl.delete", resource)
when { context has request }
unless {
  context.request.url.host == "kubernetes.example.test" && (
    (context.request.method == "GET" &&
      ["/api", "/apis", "/apis/apps/v1/namespaces/a/deployments"].contains(context.request.url.path)) ||
    (context.request.method == "DELETE" &&
      ["/apis/apps/v1/namespaces/a/deployments/api",
       "/apis/apps/v1/namespaces/a/deployments/worker"].contains(context.request.url.path))
  )
};
```

### Deployment prerequisite

Release the provider first. Recorded replies have no signed login. Before
granting either capability for a Pi trial, verify the deployed broker loads
the component with its `dekopon:storage/workspace@0.2.0` import. Require
real broker evidence that signed requests preserve `application/apply-patch+yaml`,
`application/merge-patch+json`, `application/json-patch+json` and
`application/strategic-merge-patch+json` and their bodies, including the
JSON Patch array. The existing JSON-object check cannot admit all four.
Verify gateway operation and body checks still reject invalid requests.
Prove the binding and Cedar together allow the exact discovery and scoped
reads above and deny requests outside that scope, including a different
port on the same host. This release adds no grants and leaves the broker
and K3 configuration unchanged.

## Request budgets

Set `maxRequests` and the login's `maxInjections` to cover the same total
for each invocation, including discovery, previews and any list pages.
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
| `top pod NAME` or `top node NAME` | 3 |
| `events` or a `top` list | 12 |
| `explain` | 4 |
| `rollout status --watch=false` | 3 |
| `logs -f`, `get -w`, `get --watch-only` or waiting `rollout status` | 10 total |
| `rollout history` | 13 |
| Change or preview with `apply` | 2 plus 1 per document |
| Change or preview with `diff` | 2 plus 2 per document |
| Change with `patch` | 3 |
| Change with `scale` or `rollout restart`, `pause`, `resume` | 4 |
| Change with `rollout undo` | 14 |
| Delete by name or file, including dry run | 2 plus 1 per object |
| Delete by selector, including dry run | 2 plus up to 10 list pages plus 1 per match |
| `describe` | 13 including the object's events |
| One-shot `logs POD` | 2 plus a pod lookup unless `-c` is set, then 1 per container |
| One-shot `logs -l LABELS` or `logs TYPE/NAME` for a workload | 2 plus 10 for pod selection, 1 for the workload if named, then 1 per selected container |

A tenth page with more results stops selector deletion and undo before writing.
Ordinary lists print a warning. Narrow the request with
`-n`, `-l` or `--field-selector`. A lower broker limit aborts the command
and drops partial output. The broker's refusal is returned unchanged.
Logs default to the last 1,000 lines per container. Use `--tail=-1` or
`--tail -1` for the whole log, including the first snapshot with `-f`.
The broker's response limit still applies.
When several pods match a named workload, logs prefer a running pod and
report the selected name. A one-shot selector reads **all** matching pods,
including those already opened by follow. For 12 single-container pods on
one page, allow 15 requests (two for discovery, one list and 12 log reads).

A rate limit exits 75. Check stderr for a server-supplied wait. A request
timeout exits 124. Earlier requests may have succeeded. Neither triggers a retry.

## Finding and formatting resources

`kubectl api-resources` lists preferred versions, scope and short names.
New custom resources work through discovery. `describe` prints the object
as YAML followed by events selected by UID. For nodes it selects by kind
and name to include kubelet events. A replacement node can inherit events
until they expire. `describe` omits managed fields and the last-applied
configuration. For Secrets it shows data keys and byte
counts. Explicit JSON, YAML and raw reads can still show the values.

`get -o json` and `get -o yaml` omit `metadata.managedFields` by default,
including on watches. Use `--show-managed-fields` to include them.
JSONPath, custom columns and `--raw` still see them.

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
