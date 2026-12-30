#!/bin/sh
# Run from the root of the checkout. The key is thrown away, and nothing is sent to a cluster.
set -eu
umask 077
work=$(mktemp -d /tmp/pods.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
cp "${DEKOPON_PROVIDER_COMPONENT:-kubectl-provider.wasm}" "$work/kubectl-provider.wasm"
cp examples/pods/broker.json examples/pods/policies.cedar "$work/"
sed "s|@DIR@|$work|g" examples/pods/map.yaml > "$work/map.yaml"
openssl genrsa -out "$work/fixture.pem" 2048
dekopon-brokerd check --materialized "$work/broker.json"
