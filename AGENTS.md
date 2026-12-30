# Guidance for coding agents

This is Dekopon's `kubectl`: one Wasm component. Each form of the command proposes one capability, which the
operator grants on its own. [dekopon's AGENTS.md](https://github.com/dekopon-agents/dekopon/blob/main/AGENTS.md)
applies here too.

## What no check catches

- Reading, logs, access reviews, changing and deleting stay separate grants. A `--raw` request needs the same
  capability as the command that would send it.
- The namespace goes in the URL wherever Kubernetes allows it, because the operator's rules see the URL.
- The component never sets `authorization`.
- Don't list kinds in the code. The cluster says what it has.
- A test asserts the exact requests in their order. None of them reaches a cluster.

## Before you push

```sh
git clone --depth 1 https://github.com/dekopon-agents/provider-workflows ../provider-workflows
../provider-workflows/build.sh
DEKOPON_PROVIDER_COMPONENT="$PWD/kubectl-provider.wasm" cargo test --locked --workspace
```
