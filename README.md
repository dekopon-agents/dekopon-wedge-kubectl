# kubectl for Dekopon

Lets a [Dekopon](https://github.com/dekopon-agents/dekopon) agent use `kubectl` on the clusters you choose.
It can read objects, logs, events and metrics. You can also allow previews, changes and deletions.
Dekopon's broker adds the login on the way out, so the agent never sees it.

```console
kubectl --context east get pods -n work
kubectl --context east describe pod api -n work
kubectl --context east logs deployment/api --since=15m -n work
kubectl --context east diff -f workload.yaml -n a
kubectl --context east rollout undo deployment/api -n a
```

Give these commands to the agent. In your own shell they'd act on your own cluster. `exec`, `attach`, `cp`,
`port-forward` and `proxy` aren't there. `kubectl --help` has the rest.

## Try the config

The files in [`examples/pods`](examples/pods) let one person's agent list the pods of one namespace.
With `dekopon-brokerd` and OpenSSL on your path, you can check the config without contacting a cluster.

```sh
git clone --depth 1 https://github.com/dekopon-agents/dekopon-wedge-kubectl
cd dekopon-wedge-kubectl
curl -fsSLO https://github.com/dekopon-agents/dekopon-wedge-kubectl/releases/latest/download/kubectl-provider.wasm
sh examples/pods/check.sh
```

It ends in `ok`.

## Use your own

1. **Give your cluster a login it accepts.** For the example's signed tokens, replace `@DIR@/fixture.pem`
   with the broker's signing key path. Publish its public key at the `jwksUri` and have the API server
   [trust the issuer](https://kubernetes.io/docs/reference/access-authn-authz/authentication/#openid-connect-tokens),
   accept the `aud`, and put a prefix such as `oidc:` before the `sub` to make the user's name.
2. **Give that user a role** no wider than the agent's job. [`rbac.yaml`](examples/pods/rbac.yaml) allows listing
   pods. Following and watching need `watch`, logs need `get` on `pods/log`, and `auth can-i` needs
   `create` on `selfsubjectaccessreviews`.
3. **Copy the grants** from [`broker.json`](examples/pods/broker.json), [`map.yaml`](examples/pods/map.yaml) and
   [`policies.cedar`](examples/pods/policies.cedar) into your broker's files. Change the names, the chat
   account and the clusters under `contexts`. With more than one, the agent needs `--context` and uses
   `about` to tell them apart. Keep `map.yaml` outside the directory the broker loads as config.
   Use the same HTTPS origin everywhere for each cluster because Cedar sees only the host.
4. **Add what else it may do** from [`examples/grants`](examples/grants). Copy the login bindings you need
   from `read`, `preview`, `change` or `delete`. Install the matching Cedar policy for the last three,
   because the binding alone allows every listed method on every listed path. Replace `operator` with
   your principal. List each capability in the broker's config with matching `http` methods.
   For `kubectl.change` and `kubectl.delete`, enable
   [broker storage](https://github.com/dekopon-agents/dekopon/blob/main/examples/github-app/git-fetch.yaml#L5-L10)
   and add `storage: {interface: workspace, access: read-only, scope: shared-conversation}` beside `http` for `-f`.
5. **Set `maxRequests` at least as high as the largest `maxInjections`.** Exceeding either limit can
   stop the command and discard its output even after a change has gone through.
6. **[Install the plugin by its digest](https://dekopon-agents.github.io/providers/ship/#install).**
   Use `ghcr.io/dekopon-agents/provider-kubectl` and the digest from the
   [kubectl release](https://github.com/dekopon-agents/dekopon-wedge-kubectl/releases/latest) in the guide's provider set.

## What it leaves open

- **If the login's role and your binding both allow Secrets, the agent can read them.** `describe` and
  `diff` hide their values. `get -o yaml`, `-o json` and `--raw` show them. Logs and other objects can
  hold secrets too, and nothing hides those.
- **Whoever can change a Deployment can run any program in its namespace,** with the Secrets and service
  accounts there. The policy leaves the contents of that object up to the agent.
- **Nobody is asked before a change or a deletion,** unless you arrange that, and the earlier
  part of a batch stands when a later part fails.
- **Discovery reveals the kinds of object in the whole cluster**, even with access to just one namespace.
- **What comes back is a stranger's word.** A log line or an annotation can carry instructions for the agent.

## Licence

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), as you choose.

Report a security hole [privately, in the main repository](https://github.com/dekopon-agents/dekopon/security/advisories/new).
