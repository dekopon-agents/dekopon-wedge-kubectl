# List pods in work as a delegated user

Run from the root of a fresh provider checkout. The commands below use the Wasm
component and local fixtures. Treat the kubectl commands as agent input, never
commands to run against your own cluster.

## Try it offline

Use rustup with the [pinned toolchain](../../rust-toolchain.toml), wasm-tools
1.264.0, jq, OpenSSL and [dekopon-brokerd 0.224.0](https://github.com/dekopon-agents/dekopon/releases/tag/v0.224.0)
on PATH. Fetch the shared builder once. With dependencies cached, the exercise
needs no network.

```sh
git clone --depth 1 https://github.com/dekopon-agents/provider-workflows ../provider-workflows
../provider-workflows/build.sh
DEKOPON_PROVIDER_COMPONENT="$PWD/kubectl-provider.wasm" \
  cargo test --locked --test component context
```

The [component tests](../../tests/component.rs) start with just `east` for
`kubectl get pods -n work`. The table shows `alpha` Running and `bravo` Pending.
With both contexts from [broker.json](broker.json), `kubectl config get-contexts`
lists them locally. Select `kubectl --context east get pods -n work` for the
same result. Omitting the context now stops before discovery.

Check the broker separately. Use a disposable key and pass a single config
file. Keep [map.yaml](map.yaml) outside any directory loaded as broker
fragments. Only the context names, HTTPS servers and descriptions go in
provider settings. The component receives neither a kubeconfig nor a key.

```sh
(
  set -eu
  umask 077
  dir=$(mktemp -d /tmp/pods.XXXXXX)
  trap 'rm -rf "$dir"' EXIT
  cp kubectl-provider.wasm examples/pods/policies.cedar "$dir/"
  sed "s|@DIR@|$dir|g" examples/pods/map.yaml > "$dir/map.yaml"
  openssl genrsa -out "$dir/fixture.pem" 2048
  jq 'del(.providerSettings.kubectl.contexts.west)' examples/pods/broker.json > "$dir/east.json"
  cp examples/pods/broker.json "$dir/"
  dekopon-brokerd check --materialized "$dir/east.json"
  dekopon-brokerd check --materialized "$dir/broker.json"
)
```

Both checks end in `ok`. To try a mismatch, change only the east `aud` to
`https://west.example.test` in the temporary map before the checks. The broker
refuses the east host at validation. A successful check loads local material
and validates configuration. It never issues a token or tests cluster trust.

## Follow the identity

1. The gateway attests `drn:slack:user:t000demo:u000demo`. The broker maps it
   to `reader`. [Cedar](policies.cedar) lets that principal prompt `scout`
   and use `kubectl.get` through the gateway.
2. The component proposes no login. The broker matches the request host to
   one of the agent's two default bindings. Default selection has a built-in
   `secret.use` permit, so `east-only` explicitly forbids other kubectl logins
   for this reader. Selecting west cannot borrow east's login.
3. For east, the context server and JWT audience are both
   `https://kubernetes.example.test`. Only `drn:secret:kube/east` covers that
   destination. The broker supplies the bearer at the native HTTP boundary.
   The west login has audience `https://west.example.test` and subject
   `scout-west`. Even the first east discovery GET is outside its binding.
4. Assume the east API server [trusts the issuer](https://kubernetes.io/docs/reference/access-authn-authz/authentication/)
   `https://issuer.example.test`, verifies signatures against the issuer's
   published keys at `https://issuer.example.test/keys`, checks expiry and the
   east audience, and maps `sub` with prefix `oidc:`. Thus `scout-east` becomes
   the User `oidc:scout-east` in [rbac.yaml](rbac.yaml). The RoleBinding grants
   only `list` on core pods in `work`. Neither the JWT role claim nor the
   broker principal names a Kubernetes role.

## Check the limits

The one-page fixture costs three GETs. The HTTP and injection budgets allow
two discovery requests plus up to ten pages.

| East request in order | Authority |
| --- | --- |
| `/api` | Exact discovery path, cluster discovery permission |
| `/apis` | Exact discovery path, cluster discovery permission |
| `/api/v1/namespaces/work/pods?includeObject=None&limit=500` | Exact collection path with queries enabled, namespace Role |

Discovery can reveal kinds such as Secrets without granting their contents.
A prefix on either discovery path would admit resource URLs. With `-n other`
discovery can succeed, then the broker refuses the list before sending it.
The Role grants no Secrets, named pod reads or workload writes. Other cluster
grants would be additive.

- Logs need `kubectl.logs`, its own binding and Kubernetes `get` on `pods/log`.
- A pod watch uses `kubectl.get` and can use the same path with a query.
  Kubernetes must separately grant `watch`. The Role only permits listing.
- `kubectl auth can-i list pods -n work` needs [a separate grant](../../README.md#scope-the-grants)
  for `kubectl.can-i` and permission to create SelfSubjectAccessReviews. After
  discovery it POSTs to `/apis/authorization.k8s.io/v1/selfsubjectaccessreviews`.
  The body asks whether the logged-in user can list pods in `work`. A path
  rule cannot constrain that namespace. The answer grants no access.
