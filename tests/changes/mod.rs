use super::*;
use dekopon_policy::{
    HttpRequestFacts, PolicyEngine, PolicyRequest, PolicyTarget, PolicyWorld, RequestBody,
};
use std::sync::LazyLock;

const API: &str = "/apis/apps/v1/namespaces/a/deployments/api";
const LIST: &str = "/apis/apps/v1/namespaces/a/deployments";
const APPLY: &str = "application/apply-patch+yaml";
const MERGE: &str = "application/merge-patch+json";
const JSON_PATCH: &str = "application/json-patch+json";
const PREVIEW: &str = "dryRun=All&fieldManager=dekopon";
const MANIFEST: &str = "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: api, namespace: a}\nspec: {replicas: 2}\n";

fn deployment() -> Value {
    json!({"apiVersion":"apps/v1","kind":"Deployment","metadata":{"name":"api","namespace":"a"},"spec":{"replicas":2}})
}

fn write(path: &str, media: &str, mut body: Value) -> Exchange {
    // Cedar enables preserve_order only in the native test graph.
    body.sort_all_objects();
    let verb = if media == JSON {
        method::DELETE
    } else {
        method::PATCH
    };
    (
        Request::new(verb, path)
            .unwrap()
            .with_header(Header::text("accept", JSON).unwrap())
            .with_header(Header::text("content-type", media).unwrap())
            .with_body(serde_json::to_vec(&body).unwrap()),
        Response {
            status: 200,
            headers: vec![],
            body: serde_json::to_vec(&body).unwrap(),
        },
    )
}

fn status(mut step: Exchange, code: u16, reason: &str, message: &str) -> Exchange {
    step.1.status = code;
    step.1.body =
        serde_json::to_vec(&json!({"kind":"Status","reason":reason,"message":message})).unwrap();
    step
}

struct GrantCheck {
    binding: Value,
    engine: PolicyEngine,
    request: PolicyRequest,
}
fn request(cap: &str) -> PolicyRequest {
    let manifest = provider::manifest::<Kubectl>().unwrap();
    let item = manifest
        .capabilities
        .into_iter()
        .find(|c| c.id.as_str() == cap)
        .unwrap();
    PolicyRequest {
        principal: "operator".parse().unwrap(),
        context: dekopon_policy::PolicyContext {
            via: Some("dekopon-gatewayd".into()),
            agent: Some("operator".into()),
            ..Default::default()
        },
        target: PolicyTarget::Capability {
            capability: item.id,
            provider: "kubectl".parse().unwrap(),
            effect: item.effect,
            risk: item.risk,
        },
    }
}
static GRANTS: LazyLock<[GrantCheck; 3]> = LazyLock::new(|| {
    let world = PolicyWorld::new(
        ["operator".parse().unwrap()],
        [CHANGE, DELETE, GET].map(|id| (id.parse().unwrap(), "kubectl".parse().unwrap())),
    )
    .unwrap();
    [
        (
            CHANGE,
            include_str!("../../examples/grants/change.yaml"),
            include_str!("../../examples/grants/change.cedar"),
        ),
        (
            CHANGE,
            include_str!("../../examples/grants/preview.yaml"),
            include_str!("../../examples/grants/preview.cedar"),
        ),
        (
            DELETE,
            include_str!("../../examples/grants/delete.yaml"),
            include_str!("../../examples/grants/delete.cedar"),
        ),
    ]
    .map(|(cap, login, policy)| {
        let [binding]: [Value; 1] = serde_saphyr::from_str(login).unwrap();
        assert_eq!(binding["capabilities"], json!([cap]));
        GrantCheck {
            binding,
            engine: PolicyEngine::new(policy, &world).unwrap(),
            request: request(cap),
        }
    })
});

impl GrantCheck {
    fn check(&self, facts: &HttpRequestFacts, expected: bool) {
        let result = self
            .engine
            .authorize_http(self.request.clone(), facts.clone());
        assert!(!result.errors_present, "{result:?}");
        assert_eq!(result.allowed, expected, "{facts:?}: {result:?}");
        if expected {
            assert_eq!(self.binding["allowedHosts"], json!([facts.host]));
            assert!(
                self.binding["allowedMethods"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(facts.method))
            );
            assert!(facts.query.is_empty() || self.binding["allowQuery"] == true);
            let paths = self.binding["allowedPaths"].as_array().unwrap();
            assert!(paths.iter().all(|rule| rule["match"] == "exact"));
            assert!(paths.contains(&json!({"match":"exact","path":facts.path})));
        }
    }
}

pub(super) fn scoped(
    args: &[&str],
    cap: &str,
    input: Option<&str>,
    steps: Vec<Exchange>,
    preview: bool,
) -> ComponentOutput {
    let (result, requests) = observe(cap, proposal(args, cap), settings(), steps, input);
    let [change, preview_only, delete] = &*GRANTS;
    for recorded in requests {
        let req = recorded.guest;
        let uri = req.uri.strip_prefix("https://").unwrap();
        let host = uri.split_once('/').unwrap().0;
        let url = &uri[host.len()..];
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let facts = HttpRequestFacts {
            method: req.method,
            host: host.to_string(),
            path: path.into(),
            query: query.into(),
            content_type: req
                .headers
                .iter()
                .find(|h| h.name == "content-type")
                .map(|h| String::from_utf8(h.value.clone()).unwrap()),
            headers: req.headers.into_iter().map(|h| (h.name, h.value)).collect(),
            body: RequestBody::Buffered(req.body),
        };
        let discovery = matches!(path, "/api" | "/apis");
        change.check(&facts, cap == CHANGE || discovery);
        delete.check(&facts, cap == DELETE || discovery);
        preview_only.check(
            &facts,
            discovery || preview || (facts.method == "GET" && path == API),
        );
    }
    result
}

#[test]
fn documented_policies_deny_scope_changes_and_misleading_previews() {
    let mut facts = HttpRequestFacts {
        method: "PATCH".into(),
        host: HOST.into(),
        path: API.into(),
        query: PREVIEW.into(),
        headers: vec![("content-type".into(), APPLY.as_bytes().into())],
        body: RequestBody::Buffered(deployment().to_string().into_bytes()),
        content_type: Some(APPLY.into()),
    };
    let preview = &GRANTS[1];
    preview.check(&facts, true);
    let mut ordinary = facts.clone();
    ordinary.headers[0].1 = MERGE.as_bytes().into();
    ordinary.content_type = Some(MERGE.into());
    preview.check(&ordinary, false);
    for query in [
        "",
        "fieldManager=dekopon",
        "dryRun=All",
        "notdryRun=All&fieldManager=dekopon",
        "dryRun=All&fieldManager=dekopon&dryRun=None",
        "dryRun=All&dryRun=All&fieldManager=dekopon",
        "fieldManager=dekopon&dryRun=All",
        "dryRun=All&fieldManager=dekopon&force=true",
    ] {
        facts.query = query.into();
        preview.check(&facts, false);
    }
    facts.query = PREVIEW.into();
    for grant in GRANTS.iter() {
        let decision = grant.engine.authorize(grant.request.clone());
        assert!(decision.allowed, "{decision:?}");
        for id in [GET, CHANGE, DELETE] {
            assert_eq!(
                grant.engine.authorize(request(id)).allowed,
                id == grant.request.target.action()
            );
        }
        for method in ["GET", "POST", "PATCH", "DELETE"] {
            facts.method = method.into();
            for path in [
                "/apis/apps/v1/namespaces/b/deployments/api",
                "/apis/apps/v1/deployments",
                "/api/v1/nodes",
                "/apis/apps/v1/namespaces/a/deployments/api/status",
                "/api/v1/namespaces/a/secrets",
                "/apis/apps/v1",
                "/version",
            ] {
                facts.path = path.into();
                grant.check(&facts, false);
            }
            for path in ["/api", "/apis"] {
                facts.path = path.into();
                grant.check(&facts, method == "GET");
            }
            facts.host = "other.example.test".into();
            for path in [API, "/api", LIST] {
                facts.path = path.into();
                grant.check(&facts, false);
            }
            facts.host = HOST.into();
        }
    }
}

#[test]
fn http_grants_refuse_an_alternate_port_on_the_documented_host() {
    for grant in GRANTS.iter() {
        let host = grant.binding["allowedHosts"][0].as_str().unwrap();
        let cap = grant.request.target.action();
        let mut settings = settings();
        settings["contexts"]["east"]["server"] = format!("https://{host}:8443").into();
        let run = Harness::<Kubectl>::get(component())
            .settings(settings)
            .stdin(MANIFEST)
            .http_sequence(host, discovered([]));
        let requests = run.requests();
        let cmd = if cap == DELETE { "delete" } else { "diff" };
        let result = run.call(cap, proposal(&[cmd, "-f", "-"], cap));
        let Err(HarnessError::HttpExchange {
            step: 1,
            problem: HttpMismatch::Changed,
            failure: Some(failure),
        }) = result
        else {
            panic!("expected an origin refusal, got {result:?}");
        };
        assert!(
            failure.error.to_string().contains("denied"),
            "{}",
            failure.error
        );
        assert!(requests().is_empty());
    }
}

#[test]
fn previews_share_one_exact_apply_patch_and_diff_distinguishes_new_unchanged_changed_and_failure() {
    let preview = || write(&format!("{API}?{PREVIEW}"), APPLY, deployment());
    let result = scoped(
        &["apply", "-f", "-", "--dry-run=server"],
        CHANGE,
        Some(MANIFEST),
        discovered([preview()]),
        true,
    );
    assert_eq!(result.status, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        format!("{API} applied (server dry run)\n").as_bytes()
    );
    let args = ["diff", "-f", "-"];
    let live = get(API, JSON, &deployment().to_string());
    let result = scoped(
        &args,
        CHANGE,
        Some(MANIFEST),
        discovered([live.clone(), preview()]),
        true,
    );
    assert_eq!(result.status, 0);
    assert!(result.stdout.is_empty());
    let mut old = deployment();
    old["spec"]["replicas"] = 1.into();
    for (read, removed) in [
        (
            status(live.clone(), 404, "NotFound", "missing"),
            String::new(),
        ),
        (get(API, JSON, &old.to_string()), format!("-{old}\n")),
    ] {
        let result = scoped(
            &args,
            CHANGE,
            Some(MANIFEST),
            discovered([read, preview()]),
            true,
        );
        assert_eq!(result.status, 1);
        assert_eq!(result.stderr, "differences found\n");
        assert_eq!(
            result.stdout,
            format!(
                "--- live {API}\n+++ preview {API}\n{removed}+{}\n",
                deployment()
            )
            .as_bytes()
        );
    }
    let result = scoped(
        &args,
        CHANGE,
        Some(MANIFEST),
        discovered([status(live, 403, "Forbidden", "cannot read")]),
        true,
    );
    assert_eq!(result.status, 2);
    assert_eq!(
        result.stderr,
        "Error from server (Forbidden): cannot read\n"
    );
}

#[test]
fn diff_compares_secret_values_before_hiding_them_on_both_sides() {
    let path = "/api/v1/namespaces/a/secrets/demo";
    let input =
        json!({"apiVersion":"v1","kind":"Secret","metadata":{"name":"demo","namespace":"a"}});
    let mut live = input.clone();
    live["data"] = json!({"token":"YWFh"});
    live["stringData"] = json!({"password":"synthetic-text"});
    live["metadata"]["annotations"] = json!({
        "kubectl.kubernetes.io/last-applied-configuration":"synthetic-config",
        "purpose":"demo"
    });
    let mut changed = live.clone();
    changed["data"]["token"] = "YmJi".into();
    let read = get(path, JSON, &live.to_string());
    for (get_secret, proposed, exit) in [
        (read.clone(), &live, 0),
        (read.clone(), &changed, 1),
        (status(read, 404, "NotFound", "missing"), &changed, 1),
    ] {
        let existing = get_secret.1.status == 200;
        let mut preview = write(&format!("{path}?{PREVIEW}"), APPLY, input.clone());
        preview.1.body = serde_json::to_vec(proposed).unwrap();
        let result = observe(
            CHANGE,
            proposal(&["diff", "-f", "-"], CHANGE),
            settings(),
            discovered([get_secret, preview]),
            Some(&input.to_string()),
        )
        .0;
        assert_eq!(result.status, exit, "{}", result.stderr);
        let output = String::from_utf8(result.stdout).unwrap();
        for marker in [
            "YWFh",
            "YmJi",
            "synthetic-",
            "stringData",
            "last-applied-configuration",
        ] {
            assert!(!output.contains(marker));
            assert!(!result.stderr.contains(marker));
        }
        if exit == 0 {
            assert!(output.is_empty());
        } else {
            assert!(output.contains("purpose"));
            assert!(output.contains("3 bytes"));
            assert_eq!(output.contains("Only hidden fields differ"), existing);
        }
    }
}

#[test]
fn malformed_yaml_reports_the_cause_and_location_without_source_lines() {
    let input = "apiVersion: v1\nkind: Secret\nmetadata: {name: demo}\nstringData: {password: synthetic-marker, password: duplicate}\n";
    for (cmd, cap) in [
        ("apply", CHANGE),
        ("diff", CHANGE),
        ("delete", DELETE),
        ("patch", CHANGE),
    ] {
        let result = if cmd == "patch" {
            run(
                &[cmd, "secret", "demo", "--type=merge", "-p", input],
                cap,
                vec![],
            )
        } else {
            observe(
                cap,
                proposal(&[cmd, "-f", "-"], cap),
                settings(),
                discovered([]),
                Some(input),
            )
            .0
        };
        assert_eq!(result.status, 2);
        assert!(result.stdout.is_empty());
        assert!(!result.stderr.contains("synthetic-marker"), "{cmd}");
        assert!(
            result.stderr.contains("duplicate mapping key"),
            "{}",
            result.stderr
        );
        assert!(
            result.stderr.contains("line 4, column"),
            "{}",
            result.stderr
        );
    }
}

#[test]
fn yaml_volume_modes_are_octal_and_quoted_values_stay_strings() {
    let patch = r#"spec:
  template:
    metadata: {annotations: {example: "0400"}}
    spec:
      volumes:
        - name: private
          secret: {secretName: demo, defaultMode: 0400}
        - name: scripts
          configMap: {name: scripts, defaultMode: 0755}
"#;
    let spec = json!({"template":{
        "metadata":{"annotations":{"example":"0400"}},
        "spec":{"volumes":[
            {"name":"private","secret":{"secretName":"demo","defaultMode":256}},
            {"name":"scripts","configMap":{"name":"scripts","defaultMode":493}}
        ]}
    }});
    let input = MANIFEST.replace("spec: {replicas: 2}", patch);
    let mut body = deployment();
    body["spec"] = spec.clone();
    for (args, query) in [
        (&["apply", "-f", "-"][..], "fieldManager=dekopon"),
        (&["apply", "-f", "-", "--dry-run=server"], PREVIEW),
        (&["diff", "-f", "-"], PREVIEW),
    ] {
        let mut steps = discovered([]);
        if args[0] == "diff" {
            steps.push(get(API, JSON, &body.to_string()));
        }
        steps.push(write(&format!("{API}?{query}"), APPLY, body.clone()));
        let result = scoped(args, CHANGE, Some(&input), steps, query == PREVIEW);
        assert_eq!(result.status, 0, "{}", result.stderr);
    }
    let result = scoped(
        &[
            "patch",
            "deploy",
            "api",
            "-n",
            "a",
            "--type=merge",
            "-p",
            patch,
        ],
        CHANGE,
        None,
        discovered([write(API, MERGE, json!({"spec":spec}))]),
        false,
    );
    assert_eq!(result.status, 0, "{}", result.stderr);
}

#[test]
fn scale_from_zero_accepts_an_omitted_count_and_checks_the_version() {
    let path = format!("{API}/scale");
    let args = [
        "scale",
        "deploy/api",
        "-n",
        "a",
        "--replicas=1",
        "--current-replicas=0",
    ];
    let result = scoped(
        &args,
        CHANGE,
        None,
        discovered([
            get(
                &path,
                JSON,
                r#"{"apiVersion":"autoscaling/v1","kind":"Scale","metadata":{"resourceVersion":"41"},"spec":{}}"#,
            ),
            write(
                &path,
                MERGE,
                json!({"metadata":{"resourceVersion":"41"},"spec":{"replicas":1}}),
            ),
        ]),
        false,
    );
    assert_eq!(result.status, 0, "{}", result.stderr);
    assert_eq!(result.stdout, b"deploy/api scaled to 1\n");
    for invalid in [
        json!(null),
        json!({"replicas":null}),
        json!({"replicas":"0"}),
    ] {
        let scale = json!({"metadata":{"resourceVersion":"41"},"spec":invalid});
        let result = scoped(
            &args,
            CHANGE,
            None,
            discovered([get(&path, JSON, &scale.to_string())]),
            false,
        );
        assert_eq!(result.status, 1);
        assert!(
            result.stderr.starts_with("invalid Kubernetes response: "),
            "{}",
            result.stderr
        );
    }
}

#[test]
fn writes_reject_mismatched_capabilities_before_http() {
    for (cap, args) in [
        (CHANGE, &["apply", "-f", "-"][..]),
        (CHANGE, &["diff", "-f", "-"]),
        (CHANGE, &["scale", "deployment/api", "--replicas=1"]),
        (
            CHANGE,
            &["patch", "deployment", "api", "--type=json", "-p", "[]"],
        ),
        (CHANGE, &["rollout", "restart", "deployment/api"]),
        (CHANGE, &["rollout", "undo", "deployment/api"]),
        (CHANGE, &["rollout", "pause", "deployment/api"]),
        (CHANGE, &["rollout", "resume", "deployment/api"]),
        (DELETE, &["delete", "deployment", "api"]),
        (GET, &["rollout", "history", "deployment/api"]),
        (GET, &["rollout", "status", "deployment/api"]),
        (LOGS, &["get", "--raw", "/api/v1/namespaces/a/pods/api/log"]),
    ] {
        let input = proposal(args, cap);
        for wrong in [GET, LOGS, CAN_I, CHANGE, DELETE]
            .into_iter()
            .filter(|w| *w != cap)
        {
            let result = invoke(wrong, input.clone(), settings(), vec![]);
            assert_eq!(result.status, 1);
            assert_eq!(result.stderr, "command does not match capability\n");
        }
    }
}

#[test]
fn apply_honors_versions_namespaces_and_force_for_yaml_and_json() {
    let custom = json!({"apiVersion":"lab.test/v2","kind":"Lantern","metadata":{"name":"red"}});
    let mut resolved = custom.clone();
    resolved["metadata"]["namespace"] = "a".into();
    let result = scoped(
        &["apply", "-f", "-", "-n", "a", "--force-conflicts"],
        CHANGE,
        Some(&format!("{MANIFEST}---\n{custom}")),
        discovered([
            write(
                &format!("{API}?fieldManager=dekopon&force=true"),
                APPLY,
                deployment(),
            ),
            write(
                "/apis/lab.test/v2/namespaces/a/lanterns/red?fieldManager=dekopon&force=true",
                APPLY,
                resolved,
            ),
        ]),
        false,
    );
    assert_eq!(result.status, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        format!("{API} applied\n/apis/lab.test/v2/namespaces/a/lanterns/red applied\n").as_bytes()
    );
    let body = json!({"apiVersion":"lab.test/v1","kind":"Lantern","metadata":{"name":"red","namespace":"default"}});
    let result = observe(
        CHANGE,
        proposal(&["apply", "-f", "-"], CHANGE),
        settings(),
        discovered([write(
            "/apis/lab.test/v1/namespaces/default/lanterns/red?fieldManager=dekopon",
            APPLY,
            body,
        )]),
        Some(&custom.to_string().replace("v2", "v1")),
    )
    .0;
    assert_eq!(result.status, 0, "{}", result.stderr);
    for (cmd, cap) in [("apply", CHANGE), ("diff", CHANGE), ("delete", DELETE)] {
        let result = observe(
            cap,
            proposal(&[cmd, "-n", "default", "-f", "-"], cap),
            settings(),
            discovered([]),
            Some(MANIFEST),
        )
        .0;
        assert_eq!(
            result.stderr,
            "api has namespace a, conflicting with -n default\n"
        );
    }
}

#[test]
fn refused_apply_keeps_field_conflicts_and_stops_before_the_third_document() {
    let apply = || write(&format!("{API}?fieldManager=dekopon"), APPLY, deployment());
    let args = ["apply", "-f", "-"];
    let result = scoped(
        &args,
        CHANGE,
        Some(MANIFEST),
        discovered([status(
            apply(),
            409,
            "Conflict",
            "conflict with autoscaler: .spec.replicas",
        )]),
        false,
    );
    assert_eq!(result.status, 1);
    assert_eq!(
        result.stderr,
        format!(
            "{API} refused: Error from server (Conflict): conflict with autoscaler: .spec.replicas\n"
        )
    );
    let input = format!(
        "{MANIFEST}---\n{}---\n{}",
        MANIFEST.replace("name: api", "name: second"),
        MANIFEST.replace("name: api", "name: third")
    );
    let mut second = deployment();
    second["metadata"]["name"] = "second".into();
    let steps = discovered([
        apply(),
        status(
            write(
                &format!("{LIST}/second?fieldManager=dekopon"),
                APPLY,
                second,
            ),
            403,
            "Forbidden",
            "cannot patch second",
        ),
    ]);
    let result = observe(
        CHANGE,
        proposal(&args, CHANGE),
        settings(),
        steps,
        Some(&input),
    )
    .0;
    assert_eq!(result.status, 1);
    assert_eq!(
        result.stdout,
        format!("{API} applied\n{LIST}/third untried\n").as_bytes()
    );
    assert_eq!(
        result.stderr,
        format!("{LIST}/second refused: Error from server (Forbidden): cannot patch second\n")
    );
}

#[test]
fn patch_media_types_preserve_objects_and_ordered_operations() {
    for (format, media, body) in [
        ("merge", MERGE, json!({"spec":{"replicas":3}})),
        (
            "strategic",
            "application/strategic-merge-patch+json",
            json!({"spec":{"paused":true}}),
        ),
        (
            "json",
            JSON_PATCH,
            json!([{"op":"test","path":"/spec/replicas","value":2},{"op":"replace","path":"/spec/replicas","value":3}]),
        ),
    ] {
        let result = both_targets(
            &["patch"],
            "deploy",
            "api",
            &[
                "-n",
                "a",
                &format!("--type={format}"),
                "-p",
                &body.to_string(),
            ],
            CHANGE,
            discovered([write(API, media, body)]),
        );
        assert_eq!(result, format!("{API} patched\n"));
    }
}

#[test]
fn scale_checks_both_the_count_and_the_version_at_the_write() {
    let path = format!("{API}/scale");
    let scale = get(
        &path,
        JSON,
        r#"{"metadata":{"resourceVersion":"41"},"spec":{"replicas":2}}"#,
    );
    let patch = write(
        &path,
        MERGE,
        json!({"metadata":{"resourceVersion":"41"},"spec":{"replicas":3}}),
    );
    let mut args = [
        "scale",
        "deploy/api",
        "-n",
        "a",
        "--replicas=3",
        "--current-replicas=2",
    ];
    let success = both_targets(
        &["scale"],
        "deploy",
        "api",
        &args[2..],
        CHANGE,
        discovered([scale.clone(), patch.clone()]),
    );
    assert_eq!(success, "deploy/api scaled to 3\n");
    let stale = scoped(
        &args,
        CHANGE,
        None,
        discovered([
            scale.clone(),
            status(
                patch,
                409,
                "Conflict",
                "resourceVersion 41 is stale, now 42",
            ),
        ]),
        false,
    );
    assert_eq!(stale.status, 1);
    assert_eq!(
        stale.stderr,
        format!(
            "{path} refused: Error from server (Conflict): resourceVersion 41 is stale, now 42\n"
        )
    );
    args[5] = "--current-replicas=1";
    let mismatch = scoped(&args, CHANGE, None, discovered([scale]), false);
    assert_eq!(mismatch.status, 1);
    assert_eq!(
        mismatch.stderr,
        format!("expected 1 replicas, found 2, inspect with kubectl get --raw {path}\n")
    );
}

#[test]
fn rollout_changes_are_conditional_and_undo_restores_only_the_owned_template() {
    let current = get(
        API,
        JSON,
        r#"{"metadata":{"uid":"current","resourceVersion":"7"},"spec":{"selector":{"matchLabels":{"app":"api"}}}}"#,
    );
    for (action, spec, expected) in [
        ("pause", json!({"paused":true}), "paused"),
        ("resume", json!({"paused":false}), "resumed"),
        (
            "restart",
            json!({"template":{"metadata":{"annotations":{"kubectl.kubernetes.io/restartedAt":"1970-01-01T00:02:00Z"}}}}),
            "restarted",
        ),
    ] {
        let result = both_targets(
            &["rollout", action],
            "deploy",
            "api",
            &["-n", "a"],
            CHANGE,
            discovered([
                current.clone(),
                write(
                    API,
                    MERGE,
                    json!({"metadata":{"resourceVersion":"7"},"spec":spec}),
                ),
            ]),
        );
        assert_eq!(result, format!("deploy/api {expected}\n"));
    }
    let record = |uid: &str, n: &str| json!({"metadata":{"ownerReferences":[{"controller":true,"uid":uid}],"annotations":{"deployment.kubernetes.io/revision":n}},"spec":{"template":{"metadata":{"labels":{"pod-template-hash":"abc","app":"api"}},"spec":{"containers":[{"image":n}]}}}});
    let records =
        json!({"items":[record("current","10"),record("current","2"),record("other","9")]});
    let result = both_targets(
        &["rollout", "undo"],
        "deploy",
        "api",
        &["-n", "a"],
        CHANGE,
        discovered([
            current,
            get(
                "/apis/apps/v1/namespaces/a/replicasets?labelSelector=app%3Dapi&limit=500",
                JSON,
                &records.to_string(),
            ),
            write(
                API,
                JSON_PATCH,
                json!([{"op":"test","path":"/metadata/resourceVersion","value":"7"},{"op":"replace","path":"/spec/template","value":{"metadata":{"labels":{"app":"api"}},"spec":{"containers":[{"image":"2"}]}}}]),
            ),
        ]),
    );
    assert_eq!(result, "deploy/api rolled back\n");
}

fn deletion(uid: Option<&str>) -> Value {
    let mut body =
        json!({"apiVersion":"v1","kind":"DeleteOptions","propagationPolicy":"Background"});
    if let Some(uid) = uid {
        body["preconditions"] = json!({"uid":uid});
    }
    body
}

#[test]
fn delete_by_name_or_document_sends_one_delete_options_body_per_object() {
    let body = json!({"apiVersion":"v1","kind":"DeleteOptions","gracePeriodSeconds":30,"dryRun":["All"],"propagationPolicy":"Foreground"});
    let result = scoped(
        &[
            "delete",
            "deploy",
            "api",
            "worker",
            "-n",
            "a",
            "--dry-run=server",
            "--cascade=foreground",
            "--grace-period=30",
        ],
        DELETE,
        None,
        discovered(
            ["api", "worker"]
                .map(|name| write(&format!("{LIST}/{name}?dryRun=All"), JSON, body.clone())),
        ),
        false,
    );
    assert_eq!(result.status, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        format!("{API} deleted (server dry run)\n{LIST}/worker deleted (server dry run)\n")
            .as_bytes()
    );
    let result = scoped(
        &["delete", "-f", "-"],
        DELETE,
        Some(MANIFEST),
        discovered([write(API, JSON, deletion(None))]),
        false,
    );
    assert_eq!(
        result.stdout,
        format!("{API} deletion requested\n").as_bytes()
    );
}

#[test]
fn selector_deletion_finishes_listing_before_any_write_and_spares_replacements() {
    let path = format!("{LIST}?labelSelector=app%3Dapi&limit=500");
    let args = ["delete", "deploy", "-n", "a", "-l", "app=api"];
    let first = get(
        &path,
        JSON,
        r#"{"metadata":{"continue":"t+"},"items":[{"metadata":{"name":"api","uid":"1"}}]}"#,
    );
    for (page, cause) in [
        (
            r#"{"metadata":{"remainingItemCount":1},"items":[{"metadata":{"name":"api","uid":"1"}}]}"#,
            "incomplete list without a continuation token",
        ),
        (
            r#"{"items":[{"metadata":{"name":"api","uid":"1","namespace":"b"}}]}"#,
            "selector returned another namespace",
        ),
    ] {
        let result = scoped(
            &args,
            DELETE,
            None,
            discovered([get(&path, JSON, page)]),
            false,
        );
        assert_eq!(
            result.stderr,
            format!("invalid Kubernetes response: {cause}\n")
        );
    }
    let next = format!("{path}&continue=t%2B");
    let result = scoped(
        &args,
        DELETE,
        None,
        discovered([
            first.clone(),
            get(
                &next,
                JSON,
                r#"{"items":[{"metadata":{"name":"worker","uid":"2"}}]}"#,
            ),
            write(API, JSON, deletion(Some("1"))),
            status(
                write(&format!("{LIST}/worker"), JSON, deletion(Some("2"))),
                409,
                "Conflict",
                "UID precondition 2 does not match 3",
            ),
        ]),
        false,
    );
    assert_eq!(result.status, 1);
    assert_eq!(
        result.stdout,
        format!("{API} deletion requested\n").as_bytes()
    );
    assert_eq!(
        result.stderr,
        format!(
            "{LIST}/worker refused: Error from server (Conflict): UID precondition 2 does not match 3\n"
        )
    );
    let result = scoped(
        &args,
        DELETE,
        None,
        discovered([
            first.clone(),
            get(&next, JSON, r#"{"items":[{"metadata":{"name":"worker"}}]}"#),
        ]),
        false,
    );
    assert_eq!(result.stderr, "invalid Kubernetes response: uid\n");
    let result = scoped(
        &args,
        DELETE,
        None,
        discovered(std::iter::once(first).chain(
            (1..10).map(|_| get(&next, JSON, r#"{"metadata":{"continue":"t+"},"items":[]}"#)),
        )),
        false,
    );
    assert_eq!(result.status, 1);
    assert_eq!(
        result.stderr,
        "invalid Kubernetes response: incomplete list after 10 pages, narrow the selector\n"
    );
}

#[test]
fn missing_preview_replies_never_suggest_a_persistent_write() {
    for (args, cap, exit) in [
        (&["apply", "-f", "-", "--dry-run=server"][..], CHANGE, 1),
        (&["diff", "-f", "-"], CHANGE, 2),
        (&["delete", "-f", "-", "--dry-run=server"], DELETE, 1),
    ] {
        let mut steps = discovered([]);
        if args[0] == "diff" {
            steps.push(get(API, JSON, &deployment().to_string()));
        }
        let step = if cap == DELETE {
            let mut body = deletion(None);
            body["dryRun"] = json!(["All"]);
            write(&format!("{API}?dryRun=All"), JSON, body)
        } else {
            write(&format!("{API}?{PREVIEW}"), APPLY, deployment())
        };
        steps.push(status(step, 504, "Timeout", "no response"));
        let result = scoped(args, cap, Some(MANIFEST), steps, cap == CHANGE);
        assert_eq!(result.status, exit);
        assert_eq!(
            result.stderr,
            format!("{API} preview unavailable: Error from server (Timeout): no response\n")
        );
    }
}

#[test]
fn lost_patch_reply_reports_unknown_after_two_gets_and_just_one_patch() {
    let mut step = write(API, MERGE, json!({"spec":{"replicas":3}}));
    // The test transport records the request before the HTTP decoder rejects the oversized header name.
    step.1
        .headers
        .push(Header::text("x".repeat(65536), "lost").unwrap());
    let args = [
        "patch",
        "deploy",
        "api",
        "-n",
        "a",
        "--type=merge",
        "-p",
        r#"{"spec":{"replicas":3}}"#,
    ];
    let timed_out = status(
        write(API, MERGE, json!({"spec":{"replicas":3}})),
        504,
        "Timeout",
        "no response",
    );
    let result = scoped(&args, CHANGE, None, discovered([timed_out]), false);
    assert_eq!(result.status, 1);
    assert_eq!(
        result.stderr,
        format!(
            "Error from server (Timeout): no response. Write outcome unknown, inspect with kubectl get --raw {API} before retrying\n"
        )
    );
    let mut reason_only = write(API, MERGE, json!({"spec":{"replicas":3}}));
    reason_only.1.status = 504;
    reason_only.1.body = br#"{"kind":"Status","reason":"Timeout"}"#.to_vec();
    let result = scoped(&args, CHANGE, None, discovered([reason_only]), false);
    assert_eq!(result.status, 1);
    assert_eq!(
        result.stderr,
        format!(
            "Error from server (Timeout): HTTP 504. Write outcome unknown, inspect with kubectl get --raw {API} before retrying\n"
        )
    );
    let result = scoped(&args, CHANGE, None, discovered([step]), false);
    assert_eq!(result.status, 1, "{}", result.stderr);
    assert_eq!(
        result.stderr,
        format!(
            "The connection to the server failed before a whole answer came (protocol). Write outcome unknown, inspect with kubectl get --raw {API} before retrying\n"
        )
    );
    assert!(result.stdout.is_empty());
}

#[test]
fn a_broker_abort_after_the_first_write_keeps_the_host_refusal() {
    let run = Harness::<Kubectl>::get(component())
        .settings(settings())
        .stdin(format!(
            "{MANIFEST}---\n{}",
            MANIFEST.replace("name: api", "name: worker")
        ))
        .http_sequence(
            HOST,
            discovered([write(
                &format!("{API}?fieldManager=dekopon"),
                APPLY,
                deployment(),
            )]),
        );
    let requests = run.requests();
    let result = run.call(CHANGE, proposal(&["apply", "-f", "-"], CHANGE));
    let Err(HarnessError::HttpExchange {
        step: 4,
        problem: HttpMismatch::Extra,
        failure: Some(failure),
    }) = result
    else {
        panic!("expected a host refusal")
    };
    assert_eq!(
        failure.error.to_string(),
        "broker rejected host call host-call-limit from provider kubectl capability kubectl.change"
    );
    let recorded = requests();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[2].guest.method, "PATCH");
}

#[test]
fn native_workspace_files_drive_apply_diff_and_delete_under_read_only_access() {
    use dekopon_provider_sdk::{
        Capability, EffectKind, Proposal, Provider, RiskLevel, Stdout, Usage,
    };
    use dekopon_provider_sdk_testkit::{HttpScript, StorageAccess, Workspace};

    struct Seed;
    impl Provider for Seed {
        const ID: &'static str = "kubectl";
        const COMMAND_WORDS: &'static [&'static str] = &["kubectl"];
        const DESCRIPTION: &'static str = "Workspace fixture";
        type Args = dekopon_kubectl_provider::Args;
        type Capabilities = (Seed,);
        fn propose(_: Self::Args, _: bool) -> Result<Proposal<Self>, Usage> {
            Ok(Proposal::to::<Seed>(()))
        }
    }
    impl Capability for Seed {
        type Provider = Seed;
        const NAME: &'static str = "seed";
        const DESCRIPTION: &'static str = "Write fixture";
        const EFFECT: EffectKind = EffectKind::LocalWrite;
        const RISK: RiskLevel = RiskLevel::Low;
        type Input = ();
        type Needs = provider::Storage<provider::Workspace>;
        type Error = dekopon_kubectl_provider::Error;
        fn run(_: (), files: Self::Needs, _: &mut Stdout) -> Result<(), Self::Error> {
            let file = files.stage("workload.yaml", provider::workspace::StageFrom::Empty)?;
            file.write_at(0, MANIFEST.as_bytes())?;
            file.publish()?;
            Ok(())
        }
    }
    let workspace = Workspace::new().unwrap();
    let seed = Native::<Seed>::new()
        .workspace(&workspace, StorageAccess::ReadWrite)
        .call("kubectl.seed", "null");
    assert_eq!(seed.status, 0, "{}", seed.stderr);

    let groups = include_str!("../fixtures/apis.json");
    for (cap, cmd, last) in [
        (
            CHANGE,
            "apply",
            write(&format!("{API}?fieldManager=dekopon"), APPLY, deployment()),
        ),
        (
            CHANGE,
            "diff",
            write(&format!("{API}?{PREVIEW}"), APPLY, deployment()),
        ),
        (DELETE, "delete", write(API, JSON, deletion(None))),
    ] {
        // Native supplies the same reply to each GET and refuses other methods.
        let native = Native::<Kubectl>::new()
            .workspace(&workspace, StorageAccess::ReadOnly)
            .settings(settings())
            .http(HttpScript::new(HOST, method::GET, get("/", JSON, groups).1));
        let result = native.call(
            cap,
            &proposal(&[cmd, "-f", "workload.yaml"], cap).to_string(),
        );
        assert_eq!(result.stderr, "origin is not scripted\n");
        let mut expected = discovered([]);
        if cmd == "diff" {
            expected.push(get(API, JSON, groups));
        }
        expected.push(last);
        let requests: Vec<_> = expected
            .into_iter()
            .map(|(mut request, _)| {
                request.uri.insert_str(0, &format!("https://{HOST}"));
                request
            })
            .collect();
        assert_eq!(native.requests(), requests);
    }
}

#[test]
fn native_cli_refuses_unbounded_deletion_and_client_side_apply() {
    for args in [
        &["delete", "deploy", "--all"][..],
        &["apply", "-f", "-", "--dry-run=client"],
        &["apply", "-f", "-", "--server-side=false"],
        &["delete", "deploy", "api", "--dry-run=client"],
    ] {
        let argv = args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let CommandRunOutcome::Rendered { status, stderr, .. } =
            provider::command::<Kubectl>(&argv, false)
        else {
            panic!("expected usage for {args:?}")
        };
        assert_ne!(status, 0);
        assert!(
            stderr.contains(args.last().unwrap().split('=').next().unwrap()),
            "{stderr}"
        );
    }
}

#[test]
fn writes_require_one_namespaced_target_and_a_nonempty_selection() {
    for cmd in ["delete", "apply", "diff"] {
        let cap = if cmd == "delete" { DELETE } else { CHANGE };
        let result = observe(
            cap,
            proposal(&[cmd, "-A", "-f", "-"], cap),
            settings(),
            vec![],
            Some(MANIFEST),
        )
        .0;
        assert_eq!(result.stderr, "select -n NAMESPACE for documents\n");
    }
    for args in [
        &["delete", "node", "example"][..],
        &["delete", "deploy", "-A", "-l", "app=api"],
    ] {
        let result = run(args, DELETE, discovered([]));
        assert_eq!(
            result.stderr,
            "choose a namespaced resource and one namespace with -n\n"
        );
    }
    for args in [
        &["delete", "deploy"][..],
        &["delete", "deploy", "-l", " "],
        &["delete", "deploy", "api", "-l", "app=api"],
    ] {
        let result = run(args, DELETE, vec![]);
        assert_eq!(
            result.stderr,
            "use delete TYPE NAME..., delete TYPE -l LABELS or delete -f FILE\n"
        );
    }
    let result = run(
        &[
            "patch",
            "deploy",
            "api",
            "-n",
            "a",
            "--type=merge",
            "-p",
            r#"{"metadata":{"namespace":"b"}}"#,
        ],
        CHANGE,
        discovered([]),
    );
    assert_eq!(
        result.stderr,
        "match patch metadata.name and metadata.namespace to the target\n"
    );
    let result = run(
        &["patch", "deploy", "api", "--type=json", "-p", "{}"],
        CHANGE,
        vec![],
    );
    assert_eq!(result.stderr, "provide a JSON Patch operations array\n");
}

#[test]
fn undo_selects_an_explicit_controller_revision_and_strips_patch_directives() {
    let path = "/apis/apps/v1/namespaces/a/statefulsets/api";
    let args = ["rollout", "undo", "sts/api", "-n", "a", "--to-revision=3"];
    let result = run(
        &args,
        CHANGE,
        discovered([
            get(
                path,
                JSON,
                r#"{"metadata":{"uid":"parent","resourceVersion":"11"},"spec":{"selector":{"matchLabels":{"app":"api"}}}}"#,
            ),
            get(
                "/apis/apps/v1/namespaces/a/controllerrevisions?labelSelector=app%3Dapi&limit=500",
                JSON,
                r#"{"items":[{"revision":3,"metadata":{"ownerReferences":[{"controller":true,"uid":"parent"}]},"data":{"spec":{"template":{"$patch":"replace","spec":{"containers":[{"image":"old"}]}}}}}]}"#,
            ),
            write(
                path,
                JSON_PATCH,
                json!([{"op":"test","path":"/metadata/resourceVersion","value":"11"},{"op":"replace","path":"/spec/template","value":{"spec":{"containers":[{"image":"old"}]}}}]),
            ),
        ]),
    );
    assert_eq!(result.stdout, b"sts/api rolled back\n");
    for action in ["restart", "undo"] {
        let result = run(
            &["rollout", action, "deploy/api", "-n", "a"],
            CHANGE,
            discovered([get(API, JSON, r#"{"spec":{"paused":true}}"#)]),
        );
        assert_eq!(
            result.stderr,
            "resume the deployment before restart or undo\n"
        );
    }
}
