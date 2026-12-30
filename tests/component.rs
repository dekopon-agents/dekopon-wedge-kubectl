mod changes;

use dekopon_kubectl_provider::Kubectl;
use dekopon_provider_sdk::provider::{Header, Request, Response, method};
use dekopon_provider_sdk::{CommandRunOutcome, provider};
use dekopon_provider_sdk_testkit::{ComponentOutput, Harness, HarnessError, HttpMismatch, Native};
use serde_json::{Value, json};

const HOST: &str = "kubernetes.example.test";
const GET: &str = "kubectl.get";
const LOGS: &str = "kubectl.logs";
const CHANGE: &str = "kubectl.change";
const DELETE: &str = "kubectl.delete";
const CAN_I: &str = "kubectl.can-i";
const JSON: &str = "application/json";
const TABLE: &str = "application/json;as=Table;v=v1;g=meta.k8s.io,application/json";
const DISCOVERY: &str = "application/json;v=v2;g=apidiscovery.k8s.io;as=APIGroupDiscoveryList";
const PODS: &str = "/api/v1/namespaces/default/pods";
const POD_LIST: &str = include_str!("fixtures/pods.json");
const POD_TABLE: &str = include_str!("fixtures/table.json");
const POD_ROWS: &str = "NAME    READY   STATUS    RESTARTS   AGE\nalpha   1/1     Running   0          2m\nbravo   0/1     Pending   0          2m\n";

type Exchange = (Request, Response);

fn get(path: &str, accept: &str, answer: &str) -> Exchange {
    (
        Request::new(method::GET, path)
            .unwrap()
            .with_header(Header::text("accept", accept).unwrap()),
        Response {
            status: 200,
            headers: vec![],
            body: answer.as_bytes().to_vec(),
        },
    )
}

fn discovered(steps: impl IntoIterator<Item = Exchange>) -> Vec<Exchange> {
    [
        get("/api", DISCOVERY, include_str!("fixtures/api.json")),
        get("/apis", DISCOVERY, include_str!("fixtures/apis.json")),
    ]
    .into_iter()
    .chain(steps)
    .collect()
}

fn settings() -> Value {
    json!({"contexts":{"east":{"server":format!("https://{HOST}"),"about":"Test cluster"}}})
}

fn proposal(args: &[&str], expected: &str) -> Value {
    let argv: Vec<_> = args.iter().map(|s| s.to_string()).collect();
    let result =
        provider::command::<Kubectl>(&argv, args.windows(2).any(|pair| pair == ["-f", "-"]));
    let CommandRunOutcome::Proposed {
        capability,
        input,
        secret_use: None,
        memory: None,
    } = result
    else {
        panic!("{args:?}: {result:?}")
    };
    assert_eq!(capability.as_str(), expected);
    input
}

fn component() -> std::ffi::OsString {
    std::env::var_os("DEKOPON_PROVIDER_COMPONENT")
        .expect("DEKOPON_PROVIDER_COMPONENT must name the freshly built component")
}

fn invoke(cap: &str, input: Value, settings: Value, steps: Vec<Exchange>) -> ComponentOutput {
    observe(cap, input, settings, steps, None).0
}

fn observe(
    cap: &str,
    input: Value,
    settings: Value,
    steps: Vec<Exchange>,
    stdin: Option<&str>,
) -> (
    ComponentOutput,
    Vec<dekopon_provider_sdk_testkit::ObservedRequest>,
) {
    let count = steps.len();
    let run = Harness::<Kubectl>::get(component())
        .clock(std::time::UNIX_EPOCH + std::time::Duration::from_secs(120))
        .settings(settings)
        .http_sequence(HOST, steps);
    let run = match stdin {
        Some(text) => run.stdin(text.as_bytes()),
        None => run,
    };
    let requests = run.requests();
    let result = run
        .call(cap, input)
        .expect("exact sequence of guest requests and responses");
    assert_eq!(result.http_calls.len(), count);
    let recorded = requests();
    for req in &recorded {
        assert!(
            !req.guest
                .headers
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("authorization"))
        );
    }
    (result, recorded)
}

fn run(args: &[&str], cap: &str, steps: Vec<Exchange>) -> ComponentOutput {
    invoke(cap, proposal(args, cap), settings(), steps)
}

fn success(args: &[&str], cap: &str, steps: Vec<Exchange>) -> String {
    let result = run(args, cap, steps);
    assert_eq!(result.status, 0, "{args:?}: {}", result.stderr);
    assert_eq!(result.stderr, "");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn native_manifest_and_help_start_with_context_selection_and_triage() {
    let manifest = provider::manifest::<Kubectl>().unwrap();
    assert_eq!(manifest.command_words, ["kubectl"]);
    assert_eq!(
        manifest
            .capabilities
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        [GET, LOGS, CAN_I, CHANGE, DELETE]
    );
    use dekopon_provider_sdk::{
        EffectKind::{ExternalWrite, ReadOnly},
        RiskLevel::{Critical, High, Low},
    };
    assert_eq!(
        manifest
            .capabilities
            .iter()
            .map(|c| (c.effect, c.risk))
            .collect::<Vec<_>>(),
        [
            (ReadOnly, Low),
            (ReadOnly, Low),
            (ReadOnly, Low),
            (ExternalWrite, High),
            (ExternalWrite, Critical)
        ]
    );
    let CommandRunOutcome::Rendered {
        stdout,
        status,
        stderr,
    } = provider::command::<Kubectl>(&["--help".into()], false)
    else {
        panic!()
    };
    assert_eq!(status, 0);
    assert!(stderr.is_empty());
    assert!(stdout.starts_with("kubectl config get-contexts\nkubectl get pods -n default\nkubectl describe pod api -n default\nkubectl logs api --previous -n default"),"{stdout}");
    for cost in [
        "10 GETs or 55s",
        "Exit 75: the server rate limited a request, and earlier ones may have succeeded; stderr gives the wait if the server named one. Exit 124: a request timed out.",
        "get on pods/log",
        "get and watch on pods",
        "list and watch",
        "get and watch on the workload",
    ] {
        assert!(stdout.contains(cost), "{stdout}");
    }
    for cmd in [
        "auth can-i get pods --subresource=log",
        "explain pod.spec.containers",
        "top pod --sort-by=memory",
        "top node worker",
        "top pod api --containers",
        "logs api --tail=-1",
        "get pod api -o yaml --show-managed-fields",
        "describe node/worker",
        "logs api -f -c app",
        "get pods -w -l app=api",
        "get pods --watch-only",
        "rollout status deployment api --timeout=30s",
        "rollout status deployment/api --watch=false",
        "rollout history deployment/api --revision=2",
        "apply -f workload.yaml --dry-run=server",
        "diff -f workload.yaml",
        "patch deployment api --type=merge",
        "scale deployment api --replicas=3 --current-replicas=2",
        "rollout restart deployment/api",
        "rollout pause deployment/api",
        "rollout resume deployment/api",
        "rollout undo deployment/api",
        "delete deployment api --dry-run=server",
    ] {
        assert!(stdout.contains(&format!("kubectl {cmd}")), "{stdout}");
    }
}

#[test]
fn pod_output_matches_kubectl_v1_34_0() {
    for (flag, expected) in [
        ("", POD_ROWS),
        (
            "wide",
            "NAME    READY   STATUS    RESTARTS   AGE   IP          NODE\nalpha   1/1     Running   0          2m    192.0.2.1   worker\nbravo   0/1     Pending   0          2m    <none>      <none>\n",
        ),
        ("name", "pod/alpha\npod/bravo\n"),
        (
            r#"jsonpath={range .items[?(@.status.phase=="Running")]}{.metadata.name}{"\t"}{.status.phase}{"\n"}{end}"#,
            "alpha\tRunning\n",
        ),
        (
            "custom-columns=NAME:.metadata.name,PHASE:.status.phase",
            "NAME    PHASE\nalpha   Running\nbravo   Pending\n",
        ),
    ] {
        let mut args = vec!["get", "pods"];
        if !flag.is_empty() {
            args.extend(["-o", flag]);
        }
        let request = if matches!(flag, "" | "wide") {
            get(
                &format!("{PODS}?includeObject=None&limit=500"),
                TABLE,
                POD_TABLE,
            )
        } else {
            get(&format!("{PODS}?limit=500"), JSON, POD_LIST)
        };
        assert_eq!(success(&args, GET, discovered([request])), expected);
    }
}

const OBJECT: &str = r#"{"apiVersion":"lab.test/v2","kind":"Lantern","metadata":{"name":"red","uid":"abc","namespace":"work"},"spec":{"power":10},"status":{"conditions":[{"type":"Ready","status":"True"}]}}"#;
const EVENTS: &str = r#"{"items":[{"metadata":{"namespace":"work"},"involvedObject":{"kind":"Lantern","name":"red"},"type":"Warning","reason":"Cold","message":"warming up"},{"metadata":{"namespace":"work"},"involvedObject":{"kind":"Lantern","name":"red"},"type":"Normal","reason":"Ready","message":"lit"}]}"#;
#[test]
fn preferred_custom_resource_supports_short_name_yaml_and_description_with_events() {
    let url = "/apis/lab.test/v2/namespaces/work/lanterns/red";
    let plain = success(
        &["get", "lanterns", "red", "-n", "work"],
        GET,
        discovered([get(&format!("{url}?includeObject=None"), TABLE, OBJECT)]),
    );
    assert_eq!(plain, "NAME   AGE\nred    <unknown>\n");
    let yaml = success(
        &["get", "ln/red", "-n", "work", "-o", "yaml"],
        GET,
        discovered([get(url, JSON, OBJECT)]),
    );
    for field in [
        "kind: Lantern",
        "metadata:",
        "name: red",
        "spec:",
        "power: 10",
        "status:",
        "conditions:",
        "type: Ready",
    ] {
        assert!(yaml.contains(field), "{yaml}");
    }
    let description = success(
        &["describe", "lantern.lab.test", "red", "-n", "work"],
        GET,
        discovered([
            get(url, JSON, OBJECT),
            get(
                "/api/v1/namespaces/work/events?fieldSelector=involvedObject.uid%3Dabc&limit=500",
                JSON,
                EVENTS,
            ),
        ]),
    );
    assert!(description.starts_with(&format!("{yaml}Events:\n")));
    assert!(description.contains("warming up"));
    assert!(description.contains("lit"));
}

#[test]
fn events_filter_kind_and_name_on_server_and_types_locally() {
    let result = success(
        &["events", "-A", "--for=ln/red", "--types=warning"],
        GET,
        discovered([get(
            "/api/v1/events?fieldSelector=involvedObject.kind%3DLantern%2CinvolvedObject.name%3Dred&limit=500",
            JSON,
            EVENTS,
        )]),
    );
    assert!(result.starts_with("NAMESPACE"));
    assert!(result.contains("warming up"));
    assert!(!result.contains("lit"));
}

#[test]
fn status_errors_keep_the_server_reason_and_message() {
    let mut forbidden = get(
        "/api/v1/namespaces/default/secrets?includeObject=None&limit=500",
        TABLE,
        r#"{"kind":"Status","reason":"Forbidden","message":"secrets is forbidden"}"#,
    );
    forbidden.1.status = 403;
    let result = run(&["get", "secrets"], GET, discovered([forbidden]));
    assert_eq!(result.status, 1);
    assert_eq!(
        result.stderr,
        "Error from server (Forbidden): secrets is forbidden\n"
    );
    assert!(result.stdout.is_empty());
}

#[test]
fn pages_print_each_row_once_and_warn_only_with_more_after_ten() {
    for n in [3, 11] {
        let mut steps = Vec::new();
        let mut expected = String::from("NAME\n");
        for i in 1..=n.min(10) {
            let mut url = format!("{PODS}?includeObject=None&limit=500");
            if i > 1 {
                url.push_str(&format!("&continue=t%2B{i}%3D"));
            }
            let token = if i < n {
                format!("t+{}=", i + 1)
            } else {
                String::new()
            };
            let page = json!({"kind":"Table","metadata":{"continue":token},"columnDefinitions":[{"name":"Name"}],"rows":[{"cells":[format!("p{i}")]}]});
            steps.push(get(&url, TABLE, &page.to_string()));
            expected.push_str(&format!("p{i}\n"));
        }
        let result = run(&["get", "pods"], GET, discovered(steps));
        assert_eq!(result.status, 0);
        assert_eq!(result.stdout, expected.as_bytes());
        assert_eq!(
            result.stderr,
            if n > 10 {
                "List cut short after 10 pages. Narrow it with -n, -l or --field-selector.\n"
            } else {
                ""
            }
        );
    }
}

#[test]
fn raw_log_paths_require_logs_even_when_called_directly() {
    let log = format!("{PODS}/alpha/log?container=app&tailLines=2");
    let args = ["get", "--raw", &log];
    assert_eq!(
        success(&args, LOGS, vec![get(&log, "*/*", "line\n")]),
        "line\n"
    );
    let wrong = invoke(GET, proposal(&args, LOGS), settings(), vec![]);
    assert_eq!(wrong.status, 1);
    assert_eq!(wrong.stderr, "command does not match capability\n");
    assert_eq!(
        success(
            &["get", "--raw", "/readyz?verbose"],
            GET,
            vec![get("/readyz?verbose", "*/*", "ok")]
        ),
        "ok"
    );
    let wrong = invoke(
        GET,
        proposal(&["auth", "can-i", "get", "pods"], CAN_I),
        settings(),
        vec![],
    );
    assert_eq!(wrong.status, 1);
    assert_eq!(wrong.stderr, "command does not match capability\n");
}

#[test]
fn streaming_connection_and_unbuilt_commands_fail_without_http() {
    let cases: &[&[&str]] = &[
        &["exec", "api", "--", "true"],
        &["create"],
        &["replace"],
        &["edit"],
        &["annotate"],
        &["label"],
        &["cordon"],
        &["drain"],
        &["get", "--raw", "/api/v1/pods?watch=true"],
        &["get", "--raw", "/api/v1/watch/pods"],
        &["get", "--raw", "/api/v1/pods?%77atch=1"],
        &[
            "get",
            "--raw",
            "/api/v1/namespaces/work/pods/api/log?follow=true",
        ],
        &["get", "--raw", "/api/v1/namespaces/work/pods/api/exec"],
        &["get", "--raw", "/api/v1/namespaces/work/pods/api/attach"],
        &[
            "get",
            "--raw",
            "/api/v1/namespaces/work/pods/api/portforward",
        ],
        &["get", "--raw", "/api/v1/proxy/nodes/x"],
        &["get", "--raw", "/api/v1/nodes/watch/proxy/metrics"],
        &[
            "get",
            "--raw",
            "/apis/apps/v1/watch/namespaces/work/deployments",
        ],
        &[
            "get",
            "--raw",
            "/api/v1/namespaces/exec/services/watch/proxy/path",
        ],
        &["get", "--raw", "/api/v1/namespaces/watch/pods/proxy/exec"],
        &[
            "get",
            "--raw",
            "/api/v1/namespaces/watch/pods/proxy/log?%66ollow=1",
        ],
    ];
    for args in cases {
        let result = run(args, if args[0] == "logs" { LOGS } else { GET }, vec![]);
        assert_eq!(result.status, 1, "{args:?}");
        assert!(result.stdout.is_empty());
        assert!(result.stderr.starts_with(&format!("kubectl {} ", args[0])));
        assert!(
            result
                .stderr
                .ends_with("is not supported yet\nSee kubectl --help for available commands.\n")
        );
    }
}

#[test]
fn raw_paths_and_namespaces_cannot_redirect_or_change_scope() {
    for raw in [
        "https://other.test/x",
        "//other.test/x",
        "/api/../version",
        "/api/%2e%2e/version",
        "/api/v1/namespaces/work/pods/x/%6cog",
        "/api/v1\\nodes",
        "/api#fragment",
    ] {
        let result = run(&["get", "--raw", raw], GET, vec![]);
        assert_eq!(result.status, 1);
        assert!(result.stderr.starts_with("use an absolute"));
    }
    let result = run(&["get", "pods", "-n", "../other"], GET, vec![]);
    assert_eq!(result.status, 1);
    assert_eq!(result.stderr, "invalid namespace \"../other\"\n");
    let result = run(&["get", "pods", "x/log"], GET, discovered([]));
    assert_eq!(result.status, 1);
    assert_eq!(result.stderr, "invalid resource name \"x/log\"\n");
}

#[test]
fn previous_logs_include_only_requested_options() {
    let url = format!("{PODS}/alpha/log?container=app&previous=true&tailLines=50");
    assert_eq!(
        success(
            &["logs", "alpha", "--previous", "--tail=50", "-c", "app"],
            LOGS,
            discovered([get(&url, "*/*", "done\n")])
        ),
        "done\n"
    );
}

#[test]
fn logs_name_default_container_bound_the_tail_and_respect_annotation() {
    let pod = json!({"metadata":{"name":"alpha"},"spec":{"containers":[{"name":"app"},{"name":"side"}],"initContainers":[{"name":"setup"}]}});
    let target = format!("{PODS}/alpha");
    let result = run(
        &["logs", "pod/alpha"],
        LOGS,
        discovered([
            get(&target, JSON, &pod.to_string()),
            get(
                &format!("{target}/log?container=app&tailLines=1000"),
                "*/*",
                "ok\n",
            ),
        ]),
    );
    assert_eq!(result.status, 0);
    assert_eq!(result.stdout, b"ok\n");
    assert_eq!(
        result.stderr,
        "Showing the last 1,000 lines per container. Set --tail to change this.\nDefaulted container \"app\" out of: app, side, setup (init)\n"
    );
    let mut annotated = pod;
    annotated["metadata"]["annotations"] =
        json!({"kubectl.kubernetes.io/default-container":"side"});
    let result = run(
        &["logs", "alpha", "--tail=20", "--timestamps", "--since=1h5m"],
        LOGS,
        discovered([
            get(&target, JSON, &annotated.to_string()),
            get(
                &format!(
                    "{target}/log?container=side&tailLines=20&sinceSeconds=3900&timestamps=true"
                ),
                "*/*",
                "ok",
            ),
        ]),
    );
    assert_eq!(result.status, 0);
    assert_eq!(result.stdout, b"ok");
    assert_eq!(
        result.stderr,
        "Defaulted container \"side\" out of: app, side, setup (init)\n"
    );
}

#[test]
fn selectors_and_workloads_resolve_pods_inside_the_selected_namespace() {
    let url = "/api/v1/namespaces/work/pods";
    let pods = r#"{"items":[{"metadata":{"name":"p"},"status":{"phase":"Pending"},"spec":{"containers":[{"name":"a"},{"name":"b"}]}},{"metadata":{"name":"q"},"status":{"phase":"Running"},"spec":{"containers":[{"name":"c"}]}}]}"#;
    let list = format!("{url}?labelSelector=app%3Ddemo&limit=500");
    let mut steps = vec![get(&list, JSON, pods)];
    for (pod, c) in [("p", "a"), ("p", "b"), ("q", "c")] {
        steps.push(get(
            &format!(
                "{url}/{pod}/log?container={c}&tailLines=1&sinceTime=2026-01-02T03%3A04%3A05Z"
            ),
            "*/*",
            c,
        ));
    }
    assert_eq!(
        success(
            &[
                "logs",
                "-l",
                "app=demo",
                "--all-containers",
                "--tail=1",
                "--since-time=2026-01-02T03:04:05Z",
                "-n",
                "work"
            ],
            LOGS,
            discovered(steps)
        ),
        "abc"
    );
    let result = run(
        &["logs", "deploy/demo", "-c", "c", "--tail=2", "-n", "work"],
        LOGS,
        discovered([
            get(
                "/apis/apps/v1/namespaces/work/deployments/demo",
                JSON,
                r#"{"spec":{"selector":{"matchLabels":{"app":"demo"}}}}"#,
            ),
            get(&list, JSON, pods),
            get(&format!("{url}/q/log?container=c&tailLines=2"), "*/*", "c"),
        ]),
    );
    assert_eq!(result.status, 0);
    assert_eq!(result.stdout, b"c");
    assert_eq!(result.stderr, "Found 2 pods, using pod/q\n");
}

#[test]
fn can_i_posts_only_the_discovered_access_review() {
    for (target, attrs, allowed) in [
        (
            "ln",
            json!({"group":"lab.test","namespace":"work","resource":"lanterns","verb":"list"}),
            true,
        ),
        (
            "no",
            json!({"group":"","resource":"nodes","verb":"list"}),
            false,
        ),
    ] {
        let body = json!({"apiVersion":"authorization.k8s.io/v1","kind":"SelfSubjectAccessReview","spec":{"resourceAttributes":attrs}});
        let mut step = get(
            "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews",
            JSON,
            &json!({"status":{"allowed":allowed}}).to_string(),
        );
        step.0.method = method::POST.into();
        step.0 = step
            .0
            .with_header(Header::text("content-type", JSON).unwrap())
            .with_body(body.to_string());
        let result = run(
            &["auth", "can-i", "list", target, "-n", "work"],
            CAN_I,
            discovered([step]),
        );
        assert_eq!(result.status, u8::from(!allowed));
        assert_eq!(
            result.stdout,
            if allowed { "yes\n" } else { "no\n" }.as_bytes()
        );
    }
}

#[test]
fn get_scopes_selectors_sorts_and_combines_targets() {
    let list = success(
        &[
            "get",
            "po",
            "-A",
            "-l",
            "a=b",
            "--field-selector=status.phase!=Failed",
            "--sort-by=.status.phase",
            "--no-headers",
            "-o",
            "custom-columns=P:.metadata.name",
        ],
        GET,
        discovered([get(
            "/api/v1/pods?labelSelector=a%3Db&fieldSelector=status.phase%21%3DFailed&limit=500",
            JSON,
            POD_LIST,
        )]),
    );
    assert_eq!(list, "bravo\nalpha\n");
    let mixed = success(
        &["get", "pods,nodes", "-n", "work", "-o", "name"],
        GET,
        discovered([
            get("/api/v1/namespaces/work/pods?limit=500", JSON, POD_LIST),
            get(
                "/api/v1/nodes?limit=500",
                JSON,
                r#"{"items":[{"metadata":{"name":"worker"}}]}"#,
            ),
        ]),
    );
    assert_eq!(mixed, "pod/alpha\npod/bravo\nnode/worker\n");
    let items = success(
        &["get", "pods", "alpha", "bravo", "-o", "json"],
        GET,
        discovered([
            get(
                &format!("{PODS}/alpha"),
                JSON,
                r#"{"metadata":{"name":"alpha"}}"#,
            ),
            get(
                &format!("{PODS}/bravo"),
                JSON,
                r#"{"metadata":{"name":"bravo"}}"#,
            ),
        ]),
    );
    let value: Value = serde_json::from_str(&items).unwrap();
    assert_eq!(
        value["items"],
        json!([{"metadata":{"name":"alpha"}},{"metadata":{"name":"bravo"}}])
    );
    let sorted = success(
        &["get", "pods", "-A", "--sort-by=.status.phase"],
        GET,
        discovered([
            get(
                "/api/v1/pods?includeObject=None&limit=500",
                TABLE,
                POD_TABLE,
            ),
            get("/api/v1/pods?limit=500", JSON, POD_LIST),
        ]),
    );
    assert!(sorted.starts_with("NAMESPACE"));
    assert!(sorted.find("bravo").unwrap() < sorted.find("alpha").unwrap());
}

fn example_settings() -> Value {
    let broker: Value = serde_json::from_str(include_str!("../examples/pods/broker.json")).unwrap();
    broker["providerSettings"]["kubectl"].clone()
}

#[test]
fn the_read_example_has_no_prefix_outside_its_namespace() {
    let bindings: [Value; 3] =
        serde_saphyr::from_str(include_str!("../examples/grants/read.yaml")).unwrap();
    for (binding, cap) in bindings.iter().zip([GET, LOGS, CAN_I]) {
        assert_eq!(binding["capabilities"], json!([cap]));
        for path in binding["allowedPaths"].as_array().unwrap() {
            let in_work = path["path"].as_str().unwrap().contains("/namespaces/work/");
            assert!(in_work || path["match"] == "exact", "{path}");
        }
    }
}

#[test]
fn delegated_pod_list_uses_the_same_east_origin_with_one_or_two_contexts() {
    let both = example_settings();
    let mut east = both.clone();
    east["contexts"].as_object_mut().unwrap().remove("west");
    for (args, settings) in [
        (vec!["get", "pods", "-n", "work"], east),
        (vec!["--context", "east", "get", "pods", "-n", "work"], both),
    ] {
        let result = invoke(
            GET,
            proposal(&args, GET),
            settings,
            discovered([get(
                "/api/v1/namespaces/work/pods?includeObject=None&limit=500",
                TABLE,
                POD_TABLE,
            )]),
        );
        assert_eq!(result.status, 0, "{}", result.stderr);
        assert_eq!(result.stderr, "");
        assert_eq!(result.stdout, POD_ROWS.as_bytes());
    }
}

#[test]
fn context_selection_and_discovery_use_only_configured_origins() {
    let clusters = example_settings();
    let list = invoke(
        GET,
        proposal(&["config", "get-contexts"], GET),
        clusters.clone(),
        vec![],
    );
    assert_eq!(list.status, 0);
    let output = String::from_utf8(list.stdout).unwrap();
    assert!(output.contains("east") && output.contains("Other cluster"));
    assert!(output.contains("https://west.example.test"));
    let missing = invoke(GET, proposal(&["version"], GET), clusters.clone(), vec![]);
    assert_eq!(missing.status, 1);
    assert_eq!(
        missing.stderr,
        "select --context NAME from kubectl config get-contexts\n"
    );
    let version = invoke(
        GET,
        proposal(&["--context", "east", "version"], GET),
        clusters,
        vec![get("/version", JSON, r#"{"gitVersion":"v1.34.0"}"#)],
    );
    assert_eq!(version.stdout, b"Server Version: v1.34.0\n");
    let resources = success(&["api-resources"], GET, discovered([]));
    assert!(
        resources.contains("lanterns")
            && resources.contains("lab.test/v2")
            && !resources.contains("lab.test/v1")
    );
}

#[test]
fn native_settings_report_all_conflicts_and_reject_the_old_contract() {
    let native = Native::<Kubectl>::new().settings(json!({
        "baseUrl":"https://old.example.test",
        "contexts":{
            "bad":{"server":"http://x.test","extra":0},
            "path":{"server":"https://x.test/sub","about":"invalid"},
            "query":{"server":"https://x.test/?value","about":"invalid"},
            "host":{"server":"https://","about":"invalid"}
        }
    }));
    let result = native.call(GET, &proposal(&["version"], GET).to_string());
    assert_eq!(result.status, 1);
    for error in [
        "unknown setting baseUrl",
        "contexts.bad.extra",
        "contexts.bad.about",
        "contexts.bad.server",
        "contexts.path.server",
        "contexts.query.server: a base URL carries no query string",
        "contexts.host.server: a base URL names a host",
    ] {
        assert!(result.stderr.contains(error), "{}", result.stderr);
    }
    assert!(!result.stderr.contains("x.test"));
    assert!(native.requests().is_empty());
}

#[test]
fn native_transport_refusal_is_returned_unchanged_without_retry() {
    let native = Native::<Kubectl>::new().settings(settings());
    let result = native.call(GET, &proposal(&["api-resources"], GET).to_string());
    assert_eq!(result.status, 1);
    assert_eq!(result.stderr, "no HTTP script\n");
    assert_eq!(
        native.requests(),
        [get(&format!("https://{HOST}/api"), DISCOVERY, "").0]
    );
}

#[test]
fn expired_and_malformed_continuations_stop_without_partial_results() {
    let first = r#"{"metadata":{"continue":"next"},"items":[{"metadata":{"name":"first"}}]}"#;
    for (status, reply, expected) in [
        (
            410,
            r#"{"kind":"Status","reason":"Expired","message":"continue token expired"}"#,
            "Error from server (Expired): continue token expired\n",
        ),
        (200, "42", "invalid Kubernetes response: items\n"),
    ] {
        let mut next = get(&format!("{PODS}?limit=500&continue=next"), JSON, reply);
        next.1.status = status;
        let result = run(
            &["get", "pods", "-o", "name"],
            GET,
            discovered([get(&format!("{PODS}?limit=500"), JSON, first), next]),
        );
        assert_eq!(result.status, 1);
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, expected);
    }
}

#[test]
fn ten_full_pages_fit_the_component_and_fallback_uses_the_clock() {
    let mut steps = Vec::new();
    for page in 0..10 {
        let mut url = format!("{PODS}?includeObject=None&limit=500");
        if page > 0 {
            url.push_str(&format!("&continue={page}"));
        }
        let token = if page == 9 {
            String::new()
        } else {
            (page + 1).to_string()
        };
        let items:Vec<_>=(0..500).map(|i|json!({"metadata":{"name":format!("pod-{}",500*page+i),"creationTimestamp":"1970-01-01T00:00:00Z"}})).collect();
        steps.push(get(
            &url,
            TABLE,
            &json!({"metadata":{"continue":token},"items":items}).to_string(),
        ));
    }
    let output = success(&["get", "pods", "--no-headers"], GET, discovered(steps));
    assert_eq!(output.lines().count(), 5000);
    assert!(output.starts_with("pod-0      2m\n"));
    assert!(output.ends_with("pod-4999   2m\n"));
}

#[test]
fn lower_request_budget_stops_at_the_broker_before_the_next_page() {
    let steps = discovered([get(
        &format!("{PODS}?limit=500"),
        JSON,
        r#"{"metadata":{"continue":"next"},"items":[]}"#,
    )]);
    let run = Harness::<Kubectl>::get(component())
        .settings(settings())
        .http_sequence(HOST, steps);
    let requests = run.requests();
    let result = run.call(GET, proposal(&["get", "pods", "-o", "name"], GET));
    assert!(matches!(
        result,
        Err(HarnessError::HttpExchange {
            step: 4,
            problem: HttpMismatch::Extra,
            failure: Some(_)
        })
    ));
    assert_eq!(requests().len(), 3);
}

#[test]
fn events_and_describe_show_the_latest_observation_of_a_series() {
    let events = r#"{"items":[{
        "involvedObject":{"kind":"Pod","name":"alpha"},"type":"Warning","reason":"BackOff","message":"retrying",
        "eventTime":"2026-01-02T09:00:00Z","series":{"count":5,"lastObservedTime":"2026-01-02T10:00:00Z"}
    }]}"#;
    let listing = success(
        &["events"],
        GET,
        discovered([get(
            "/api/v1/namespaces/default/events?limit=500",
            JSON,
            events,
        )]),
    );
    let description = success(
        &["describe", "pod", "alpha"],
        GET,
        discovered([
            get(
                &format!("{PODS}/alpha"),
                JSON,
                r#"{"metadata":{"name":"alpha","uid":"abc"}}"#,
            ),
            get(
                "/api/v1/namespaces/default/events?fieldSelector=involvedObject.uid%3Dabc&limit=500",
                JSON,
                events,
            ),
        ]),
    );
    assert!(
        listing
            .lines()
            .nth(1)
            .unwrap()
            .starts_with("2026-01-02T10:00:00Z"),
        "{listing}"
    );
    assert!(description.ends_with(&format!("Events:\n{listing}")));
}

#[test]
fn incomplete_events_keep_the_available_fields() {
    let events = r#"{"items":[{"lastTimestamp":"2026-01-02T09:00:00Z","reason":"Started","involvedObject":{"name":"alpha"}},{"eventTime":"2026-01-02T10:00:00Z","message":"ready"}]}"#;
    let output = success(
        &["events"],
        GET,
        discovered([get(
            "/api/v1/namespaces/default/events?limit=500",
            JSON,
            events,
        )]),
    );
    assert_eq!(
        output.split_whitespace().collect::<Vec<_>>(),
        [
            "LAST",
            "SEEN",
            "TYPE",
            "REASON",
            "OBJECT",
            "MESSAGE",
            "2026-01-02T09:00:00Z",
            "Started",
            "alpha",
            "2026-01-02T10:00:00Z",
            "ready"
        ]
    );
}

#[test]
fn mixed_tables_qualify_each_name_even_with_identical_columns_or_empty_kinds() {
    let url = "/apis/lab.test/v2/namespaces/default/lanterns?includeObject=None&limit=500";
    let pods = format!("{PODS}?includeObject=None&limit=500");
    let table = r#"{"kind":"Table","columnDefinitions":[{"name":"Name","format":"name"},{"name":"Age"}],"rows":[{"cells":["red","2m"]}]}"#;
    let list =
        r#"{"items":[{"metadata":{"name":"red","creationTimestamp":"1970-01-01T00:00:00Z"}}]}"#;
    for answer in [table, list] {
        assert_eq!(
            success(
                &["get", "po,ln"],
                GET,
                discovered([get(&pods, TABLE, answer), get(url, TABLE, answer)])
            ),
            "NAME      AGE\npod/red   2m\n\nNAME                   AGE\nlantern.lab.test/red   2m\n"
        );
        assert_eq!(
            success(
                &["get", "po,ln", "-o", "wide", "--no-headers"],
                GET,
                discovered([
                    get(
                        &pods,
                        TABLE,
                        r#"{"kind":"Table","columnDefinitions":[{"name":"Name"}],"rows":null}"#
                    ),
                    get(url, TABLE, answer)
                ])
            ),
            "lantern.lab.test/red   2m\n"
        );
    }
}

#[test]
fn jsonpath_columns_and_sort_share_kubectl_label_escapes() {
    let list = r#"{"items":[
        {"metadata":{"name":"alpha","labels":{"app.kubernetes.io/name":"z","k8s-app":"a.b"}}},
        {"metadata":{"name":"bravo","labels":{"app.kubernetes.io/name":"b","k8s-app":"c"}}}
    ]}"#;
    for (args, expected) in [
        (
            vec![
                "get",
                "po",
                "-o",
                r"jsonpath={.items[*].metadata.labels.app\.kubernetes\.io/name}",
            ],
            "z b",
        ),
        (
            vec![
                "get",
                "po",
                "-o",
                r"custom-columns=APP:.metadata.labels.app\.kubernetes\.io/name,KEY:.metadata.labels.k8s-app",
            ],
            "APP   KEY\nz     a.b\nb     c\n",
        ),
        (
            vec![
                "get",
                "po",
                r"--sort-by=.metadata.labels.app\.kubernetes\.io/name",
                "-o",
                "name",
            ],
            "pod/bravo\npod/alpha\n",
        ),
        (
            vec![
                "get",
                "po",
                "-o",
                r#"jsonpath={range .items[?(@.metadata.labels.k8s-app=="a.b")]}{@.metadata.labels['app.kubernetes.io/name']}{end}"#,
            ],
            "z",
        ),
    ] {
        assert_eq!(
            success(
                &args,
                GET,
                discovered([get(&format!("{PODS}?limit=500"), JSON, list)])
            ),
            expected
        );
    }
}

#[test]
fn raw_operation_words_in_object_and_namespace_names_preserve_the_grant() {
    for name in ["proxy", "watch", "follow", "exec", "attach", "portforward"] {
        for (path, cap) in [
            (format!("/api/v1/namespaces/work/pods/{name}/log"), LOGS),
            (format!("/api/v1/namespaces/{name}/pods/{name}"), GET),
            (
                format!("/apis/apps/v1/namespaces/{name}/deployments/{name}/status"),
                GET,
            ),
            (format!("/api/v1/nodes/{name}"), GET),
        ] {
            assert_eq!(
                success(&["get", "--raw", &path], cap, vec![get(&path, "*/*", "ok")]),
                "ok"
            );
        }
    }
}

#[test]
fn status_without_a_reason_retains_the_server_message() {
    let path = "/api/v1/namespaces/default/pods/lost/log";
    for body in [
        r#"{"kind":"Status","message":"connect: connection refused","code":500}"#,
        r#"{"kind":"Status","reason":"","message":"connect: connection refused","code":500}"#,
    ] {
        let mut step = get(path, "*/*", body);
        step.1.status = 500;
        let result = run(&["get", "--raw", path], LOGS, vec![step]);
        assert_eq!(result.status, 1);
        assert!(result.stdout.is_empty());
        assert_eq!(
            result.stderr,
            "Error from server: connect: connection refused\n"
        );
    }
}

#[test]
fn describe_secret_lists_key_sizes_without_values_or_last_applied_configuration() {
    let secret = json!({
        "kind":"Secret","apiVersion":"v1","type":"Opaque",
        "metadata":{
            "name":"db","uid":"abc",
            "managedFields":[{"fieldsV1":{"f:kubectl.kubernetes.io/last-applied-configuration":{}}}],
            "annotations":{
                "kubectl.kubernetes.io/last-applied-configuration":"omitted configuration",
                "purpose":"demo"
            }
        },
        "data":{"one":"YQ==","two":"YWI=","three":"YWJj","empty":""},
        "stringData":{"unused":"omitted text"}
    });
    let output = success(
        &["describe", "secrets", "db"],
        GET,
        discovered([
            get(
                "/api/v1/namespaces/default/secrets/db",
                JSON,
                &secret.to_string(),
            ),
            get(
                "/api/v1/namespaces/default/events?fieldSelector=involvedObject.uid%3Dabc&limit=500",
                JSON,
                r#"{"items":[]}"#,
            ),
        ]),
    );
    for field in [
        "purpose: demo",
        "one: 1 bytes",
        "two: 2 bytes",
        "three: 3 bytes",
        "empty: 0 bytes",
        "Events:",
    ] {
        assert!(output.contains(field), "{field}");
    }
    for value in [
        "YQ==",
        "YWI=",
        "YWJj",
        "last-applied-configuration",
        "omitted",
        "stringData",
    ] {
        assert!(!output.contains(value));
    }
}

#[test]
fn mixed_lists_recover_missing_item_types_and_identify_tables_without_names() {
    let list = r#"{"items":[{"metadata":{"name":"red"}}]}"#;
    let output = success(
        &[
            "get",
            "po,ln",
            "-o",
            r#"jsonpath={range .items[*]}{@.apiVersion}:{@.kind}{"\n"}{end}"#,
        ],
        GET,
        discovered([
            get(&format!("{PODS}?limit=500"), JSON, list),
            get(
                "/apis/lab.test/v2/namespaces/default/lanterns?limit=500",
                JSON,
                list,
            ),
        ]),
    );
    assert_eq!(output, "v1:Pod\nlab.test/v2:Lantern\n");
    let output = success(
        &["get", "po,ev", "--no-headers"],
        GET,
        discovered([
            get(
                &format!("{PODS}?includeObject=None&limit=500"),
                TABLE,
                r#"{"items":[]}"#,
            ),
            get(
                "/api/v1/namespaces/default/events?includeObject=None&limit=500",
                TABLE,
                r#"{"kind":"Table","columnDefinitions":[{"name":"Reason"}],"rows":[{"cells":["Started"]}]}"#,
            ),
        ]),
    );
    assert_eq!(output, "event   Started\n");
}

#[test]
fn companion_list_uses_the_table_snapshot_then_its_own_continuation() {
    let table = r#"{"kind":"Table","metadata":{"resourceVersion":"42"},"columnDefinitions":[{"name":"Name","format":"name"}],"rows":[{"cells":["api"]},{"cells":["api"]}]}"#;
    let args = ["get", "pods", "-A", "--sort-by=.metadata.namespace"];
    let cells = get("/api/v1/pods?includeObject=None&limit=500", TABLE, table);
    let path = "/api/v1/pods?limit=500&resourceVersion=42&resourceVersionMatch=Exact";
    let output = success(
        &args,
        GET,
        discovered([
            cells.clone(),
            get(
                path,
                JSON,
                r#"{"metadata":{"resourceVersion":"42","continue":"next"},"items":[{"metadata":{"namespace":"two","name":"api"}}]}"#,
            ),
            get(
                "/api/v1/pods?limit=500&continue=next",
                JSON,
                r#"{"metadata":{"resourceVersion":"42"},"items":[{"metadata":{"namespace":"one","name":"api"}}]}"#,
            ),
        ]),
    );
    assert_eq!(
        output,
        "NAMESPACE   NAME\none         api\ntwo         api\n"
    );
    let changed = run(
        &args,
        GET,
        discovered([
            cells,
            get(
                path,
                JSON,
                r#"{"metadata":{"resourceVersion":"43"},"items":[{"metadata":{"namespace":"three","name":"api"}},{"metadata":{"namespace":"one","name":"api"}}]}"#,
            ),
        ]),
    );
    assert_eq!(changed.status, 1);
    assert!(changed.stdout.is_empty());
    assert_eq!(
        changed.stderr,
        "invalid Kubernetes response: list changed while printing table\n"
    );
}

fn schema(group_path: &str, doc: Value) -> Vec<Exchange> {
    let path = format!("/openapi/v3/{group_path}?hash=ABC123");
    let index = json!({"paths":{group_path:{"serverRelativeURL":path}}});
    discovered([
        get("/openapi/v3", JSON, &index.to_string()),
        get(&path, JSON, &doc.to_string()),
    ])
}

#[test]
fn explain_resolves_custom_fields_in_the_requested_version() {
    let doc = json!({"components":{"schemas":{
        "Lantern":{"x-kubernetes-group-version-kind":[{"group":"lab.test","version":"v1","kind":"Lantern"}],
            "properties":{"spec":{"allOf":[{"$ref":"#/components/schemas/Spec"}]}}},
        "Spec":{"properties":{"lights":{"type":"array","items":{"$ref":"#/components/schemas/Light"}}}},
        "Light":{"type":"object","properties":{
            "color":{"type":"string"},
            "power":{"type":"integer","description":"Brightness in lumens."}
        }}
    }}});
    let steps = || schema("apis/lab.test/v1", doc.clone());
    let version = "--api-version=lab.test/v1";
    assert_eq!(
        success(&["explain", "ln.spec.lights.power", version], GET, steps()),
        "KIND: Lantern\nVERSION: lab.test/v1\nFIELD: ln.spec.lights.power <integer>\nDESCRIPTION: Brightness in lumens.\n"
    );
    let missing = run(
        &["explain", "lantern.lab.test.spec.lights.size", version],
        GET,
        steps(),
    );
    assert_eq!(missing.status, 1);
    assert_eq!(
        missing.stderr,
        "unknown field \"size\", available fields: color, power\n"
    );
    let recursive = success(
        &["explain", "lantern.spec", version, "--recursive"],
        GET,
        steps(),
    );
    assert!(
        recursive
            .ends_with("FIELDS:\n  lights <[]object>\n    color <string>\n    power <integer>\n"),
        "{recursive}"
    );
}

#[test]
fn explain_preserves_fields_and_types_beside_allof_validations() {
    let doc = json!({"components":{"schemas":{
        "Lantern":{"x-kubernetes-group-version-kind":[{"group":"lab.test","version":"v2","kind":"Lantern"}],
            "type":"object","properties":{"spec":{
                "type":"object","allOf":[{"required":["lights"]}],
                "properties":{"lights":{
                    "type":"string","description":"Lighting mode.",
                    "allOf":[{"enum":["on","off"]}]
                }}
            }}}
    }}});
    let steps = || schema("apis/lab.test/v2", doc.clone());
    assert_eq!(
        success(&["explain", "lantern.spec.lights"], GET, steps()),
        "KIND: Lantern\nVERSION: lab.test/v2\nFIELD: lantern.spec.lights <string>\nDESCRIPTION: Lighting mode.\n"
    );
    let recursive = success(&["explain", "lantern", "--recursive"], GET, steps());
    assert!(
        recursive.ends_with("FIELDS:\n  spec <object>\n    lights <string>\n"),
        "{recursive}"
    );
}

#[test]
fn explain_stays_on_the_discovered_schema_and_stops_at_recursive_references() {
    let doc = json!({"components":{"schemas":{
        "Pod":{"x-kubernetes-group-version-kind":[{"group":"","version":"v1","kind":"Pod"}],
          "properties":{"parent":{"$ref":"#/components/schemas/Pod"}}}
    }}});
    let result = success(
        &["explain", "pod", "--recursive"],
        GET,
        schema("api/v1", doc),
    );
    assert!(result.ends_with("FIELDS:\n  parent <Object>\n"));
    for url in [
        "/api/v1/namespaces/default/pods/a/log",
        "/openapi/v3/api/v1?watch=true",
    ] {
        let index = json!({"paths":{"api/v1":{"serverRelativeURL":url}}});
        let error = run(
            &["explain", "pods"],
            GET,
            discovered([get("/openapi/v3", JSON, &index.to_string())]),
        );
        assert_eq!(error.status, 1);
        assert_eq!(
            error.stderr,
            "invalid Kubernetes response: unexpected OpenAPI document URL\n"
        );
    }
}

fn metrics(step: Exchange) -> Vec<Exchange> {
    vec![
        get("/api", DISCOVERY, include_str!("fixtures/api.json")),
        get(
            "/apis",
            DISCOVERY,
            r#"{"items":[{"metadata":{"name":"metrics.k8s.io"},"versions":[{"version":"v1beta1","resources":[
            {"resource":"pods","scope":"Namespaced","responseKind":{"kind":"PodMetrics"}},
            {"resource":"nodes","scope":"Cluster","responseKind":{"kind":"NodeMetrics"}}
        ]}]}]}"#,
        ),
        step,
    ]
}

#[test]
fn top_sums_containers_and_sorts_quantities_before_formatting() {
    let pods = r#"{"items":[
        {"metadata":{"name":"small"},"containers":[{"usage":{"memory":"900Mi","cpu":"1"}}]},
        {"metadata":{"name":"large"},"containers":[{"usage":{"memory":"1100Mi","cpu":"500000n"}}]},
        {"metadata":{"name":"middle"},"containers":[{"usage":{"memory":"1Gi","cpu":"10m"}},{"usage":{"memory":"0","cpu":"5m"}}]}
    ]}"#;
    let result = success(
        &[
            "top",
            "pod",
            "--sort-by=memory",
            "-n",
            "work",
            "-l",
            "app=api",
        ],
        GET,
        metrics(get(
            "/apis/metrics.k8s.io/v1beta1/namespaces/work/pods?labelSelector=app%3Dapi&limit=500",
            JSON,
            pods,
        )),
    );
    assert_eq!(
        result,
        "NAME     CPU(cores)   MEMORY(bytes)\nlarge    1m           1100Mi\nmiddle   15m          1024Mi\nsmall    1000m        900Mi\n"
    );
    let containers = r#"{"items":[{"metadata":{"namespace":"work","name":"api"},"containers":[
        {"name":"first","usage":{"cpu":"999m","memory":"1024Ki"}},
        {"name":"second","usage":{"cpu":"1","memory":"2Mi"}}]}]}"#;
    let result = success(
        &["top", "pod", "-A", "--containers", "--sort-by=cpu"],
        GET,
        metrics(get(
            "/apis/metrics.k8s.io/v1beta1/pods?limit=500",
            JSON,
            containers,
        )),
    );
    assert_eq!(
        result.split_whitespace().collect::<Vec<_>>(),
        [
            "NAMESPACE",
            "POD",
            "NAME",
            "CPU(cores)",
            "MEMORY(bytes)",
            "work",
            "api",
            "second",
            "1000m",
            "2Mi",
            "work",
            "api",
            "first",
            "999m",
            "1Mi"
        ]
    );
}

#[test]
fn node_usage_is_cluster_scoped_and_metrics_absence_differs_from_denial() {
    let path = "/apis/metrics.k8s.io/v1beta1/nodes?limit=500";
    let args = ["top", "node", "-n", "work"];
    let result = success(
        &args,
        GET,
        metrics(get(
            path,
            JSON,
            r#"{"items":[{"metadata":{"name":"worker"},"usage":{"cpu":"1200000u","memory":"1.5Gi"}}]}"#,
        )),
    );
    assert_eq!(
        result,
        "NAME     CPU(cores)   MEMORY(bytes)\nworker   1200m        1536Mi\n"
    );
    let absent = run(&args, GET, discovered([]));
    assert_eq!(absent.status, 1);
    assert_eq!(absent.stderr, "Metrics API not available\n");
    let mut unavailable = get(
        path,
        JSON,
        r#"{"kind":"Status","reason":"ServiceUnavailable","message":"no endpoints"}"#,
    );
    unavailable.1.status = 503;
    let error = run(&args, GET, metrics(unavailable));
    assert_eq!(error.status, 1);
    assert_eq!(
        error.stderr,
        "Error from server (ServiceUnavailable): no endpoints\n"
    );
    let mut denied = get(
        path,
        JSON,
        r#"{"kind":"Status","reason":"Forbidden","message":"cannot list node metrics"}"#,
    );
    denied.1.status = 403;
    let result = run(&args, GET, metrics(denied));
    assert_eq!(result.status, 1);
    assert_eq!(
        result.stderr,
        "Error from server (Forbidden): cannot list node metrics\n"
    );
}

fn check_rollout(resource: &str, spec: Value, status: Value, exit: u8, message: &str) {
    let path = format!("/apis/apps/v1/namespaces/work/{resource}/api");
    let object = json!({"metadata":{"generation":2},"spec":spec,"status":status});
    let result = run(
        &[
            "rollout",
            "status",
            &format!("{resource}/api"),
            "--watch=false",
            "-n",
            "work",
        ],
        GET,
        discovered([get(&path, JSON, &object.to_string())]),
    );
    assert_eq!(result.status, exit, "{}", result.stderr);
    if exit == 0 {
        assert_eq!(result.stdout, format!("{message}\n").as_bytes());
        assert_eq!(result.stderr, "");
    } else {
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, format!("{message}\n"));
    }
}

#[test]
fn deployment_status_checks_progress_once_and_only_succeeds_when_done() {
    let complete =
        json!({"observedGeneration":2,"replicas":3,"updatedReplicas":3,"availableReplicas":3});
    check_rollout(
        "deployments",
        json!({"replicas":3}),
        complete.clone(),
        0,
        "deployment \"api\" successfully rolled out",
    );
    check_rollout(
        "deployments",
        json!({"replicas":3,"paused":true}),
        complete.clone(),
        1,
        "deployment \"api\" is paused",
    );
    for (field, value, message) in [
        (
            "updatedReplicas",
            json!(1),
            "Waiting for deployment \"api\" rollout to finish: 1 out of 3 new replicas have been updated...",
        ),
        (
            "availableReplicas",
            json!(2),
            "Waiting for deployment \"api\" rollout to finish: 2 of 3 updated replicas are available...",
        ),
        (
            "replicas",
            json!(4),
            "Waiting for deployment \"api\" rollout to finish: 1 old replicas are pending termination...",
        ),
        (
            "observedGeneration",
            json!(1),
            "Waiting for deployment spec update to be observed...",
        ),
        (
            "conditions",
            json!([{"type":"Progressing","status":"False","reason":"ProgressDeadlineExceeded"}]),
            "deployment \"api\" exceeded its progress deadline",
        ),
    ] {
        let mut status = complete.clone();
        status[field] = value;
        check_rollout("deployments", json!({"replicas":3}), status, 1, message);
    }
}

#[test]
fn daemon_and_stateful_rollouts_check_availability_and_revision() {
    let strategy = json!({"replicas":3,"updateStrategy":{"type":"RollingUpdate"}});
    for (available, exit, message) in [
        (
            2,
            1,
            "Waiting for daemon set \"api\" rollout to finish: 2 of 3 updated pods are available...",
        ),
        (3, 0, "daemon set \"api\" successfully rolled out"),
    ] {
        check_rollout(
            "daemonsets",
            strategy.clone(),
            json!({"observedGeneration":2,"desiredNumberScheduled":3,"updatedNumberScheduled":3,"numberAvailable":available}),
            exit,
            message,
        );
    }
    let mut status = json!({"observedGeneration":2,"readyReplicas":3,"updatedReplicas":2,"currentRevision":"a","updateRevision":"b"});
    check_rollout(
        "statefulsets",
        strategy.clone(),
        status.clone(),
        1,
        "Waiting for statefulset rolling update to complete 2 pods at revision b...",
    );
    check_rollout(
        "statefulsets",
        json!({"replicas":3,"updateStrategy":{"type":"RollingUpdate","rollingUpdate":{"partition":1}}}),
        status.clone(),
        0,
        "partitioned roll out complete: 2 new pods have been updated...",
    );
    status["currentRevision"] = json!("b");
    status["currentReplicas"] = json!(3);
    status["updatedReplicas"] = json!(3);
    check_rollout(
        "statefulsets",
        strategy,
        status,
        0,
        "statefulset rolling update complete 3 pods at revision b...",
    );
    check_rollout(
        "daemonsets",
        json!({"updateStrategy":{"type":"OnDelete"}}),
        json!({}),
        1,
        "rollout status is only available for RollingUpdate strategy type",
    );
}

#[test]
fn statefulset_rollback_requires_all_pods_at_partition_zero() {
    let spec = json!({"replicas":3,"updateStrategy":{"type":"RollingUpdate","rollingUpdate":{"partition":0}}});
    let mut status = json!({
        "observedGeneration":2,"readyReplicas":3,"currentRevision":"a","updateRevision":"a",
        "currentReplicas":2,"updatedReplicas":2
    });
    check_rollout(
        "statefulsets",
        spec.clone(),
        status.clone(),
        1,
        "Waiting for partitioned roll out to finish: 2 out of 3 new pods have been updated...",
    );
    check_rollout(
        "statefulsets",
        json!({"replicas":3,"updateStrategy":{"type":"RollingUpdate"}}),
        status.clone(),
        1,
        "Waiting for statefulset rolling update to complete 2 pods at revision a...",
    );
    status["currentReplicas"] = json!(3);
    status["updatedReplicas"] = json!(3);
    check_rollout(
        "statefulsets",
        spec,
        status,
        0,
        "partitioned roll out complete: 3 new pods have been updated...",
    );
}

fn history(resource: &str, records: &str, items: Value) -> Vec<Exchange> {
    let base = "/apis/apps/v1/namespaces/work";
    discovered([
        get(
            &format!("{base}/{resource}/api"),
            JSON,
            r#"{"metadata":{"uid":"current"},"spec":{"selector":{"matchLabels":{"app":"api"}}}}"#,
        ),
        get(
            &format!("{base}/{records}?labelSelector=app%3Dapi&limit=500"),
            JSON,
            &json!({"items":items}).to_string(),
        ),
    ])
}

#[test]
fn deployment_history_selects_the_owned_template_and_orders_revisions_numerically() {
    let record = |uid: &str, number: &str, image: &str| {
        json!({
            "metadata":{"ownerReferences":[{"controller":true,"uid":uid}],
                "annotations":{"deployment.kubernetes.io/revision":number,"kubernetes.io/change-cause":image}},
            "spec":{"template":{"spec":{"containers":[{"name":"web","image":image}]}}}
        })
    };
    let steps = || {
        history(
            "deployments",
            "replicasets",
            json!([
                record("other", "2", "unrelated"),
                record("current", "10", "latest"),
                record("current", "2", "earlier")
            ]),
        )
    };
    let mut args = vec!["rollout", "history", "deploy/api", "-n", "work"];
    assert_eq!(
        success(&args, GET, steps()),
        "REVISION   CHANGE-CAUSE\n2          earlier\n10         latest\n"
    );
    args.push("--revision=2");
    let template = success(&args, GET, steps());
    assert!(
        template.starts_with("Revision: 2\nPod Template:\nspec:\n"),
        "{template}"
    );
    assert!(template.contains("containers:") && template.contains("image: earlier"));
    assert!(!template.contains("unrelated") && !template.contains("latest"));
    args.pop();
    args.push("--revision=3");
    let missing = run(&args, GET, steps());
    assert_eq!(missing.status, 1);
    assert_eq!(
        missing.stderr,
        "unable to find the specified revision 3 in the history, omit --revision to list available revisions\n"
    );
}

#[test]
fn controller_revision_history_shows_the_saved_template_without_patch_directives() {
    let records = json!([{"revision":2,"metadata":{"ownerReferences":[{"controller":true,"uid":"current"}]},
        "data":{"spec":{"template":{"$patch":"replace","spec":{"containers":[{"image":"old"}]}}}}}]);
    for resource in ["daemonsets", "statefulsets"] {
        let template = success(
            &[
                "rollout",
                "history",
                &format!("{resource}/api"),
                "--revision=2",
                "-n",
                "work",
            ],
            GET,
            history(resource, "controllerrevisions", records.clone()),
        );
        assert!(
            template.contains("image: old") && !template.contains("$patch"),
            "{template}"
        );
    }
}

#[test]
fn named_rollouts_require_a_namespace_and_the_read_grant() {
    for action in ["history", "status"] {
        let args = ["rollout", action, "deploy/api", "-A"];
        let error = run(&args, GET, discovered([]));
        assert_eq!(error.status, 1);
        assert_eq!(error.stderr, "select -n NAMESPACE for a named object\n");
        let wrong = invoke(LOGS, proposal(&args, GET), settings(), vec![]);
        assert_eq!(wrong.status, 1);
        assert_eq!(wrong.stderr, "command does not match capability\n");
    }
}

#[test]
fn invalid_follow_and_watch_options_stop_before_discovery() {
    for (args, cap, message) in [
        (
            &["logs", "-f"][..],
            LOGS,
            "use logs POD, TYPE/NAME or -l LABELS",
        ),
        (
            &["logs", "api", "-f", "-p"],
            LOGS,
            "omit --previous to follow a running container",
        ),
        (
            &["logs", "api", "--timeout=5s"],
            LOGS,
            "use --timeout with --follow",
        ),
        (
            &["rollout", "status", "deploy/api", "--timeout=0s"],
            GET,
            "use a positive duration such as --timeout=30s",
        ),
        (
            &[
                "rollout",
                "status",
                "deploy/api",
                "--watch=false",
                "--timeout=10s",
            ],
            GET,
            "omit --timeout with --watch=false",
        ),
        (
            &["get", "po", "--timeout=10s"],
            GET,
            "use --timeout with --watch or --watch-only",
        ),
    ] {
        let result = run(args, cap, vec![]);
        assert_eq!(result.status, 1);
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, format!("{message}\n"));
    }
    for args in [
        &["get", "-w"][..],
        &["get", "po", "api", "-w"],
        &["get", "po,deploy", "-w"],
        &["get", "po/api", "-w"],
        &["get", "po", "--watch-only", "-w"],
        &["get", "--raw", "/api/v1/pods", "-w"],
        &["get", "po", "--watch", "--sort-by=.metadata.name"],
    ] {
        let result = run(args, GET, vec![]);
        assert_eq!(result.status, 1);
        assert!(result.stdout.is_empty());
        assert_eq!(
            result.stderr,
            "use get TYPE --watch or get TYPE --watch-only without --raw or --sort-by\n"
        );
    }
}

fn watch(collection: &str, version: &str, seconds: u8, events: &str) -> Exchange {
    let join = if collection.contains('?') { '&' } else { '?' };
    get(
        &format!("{collection}{join}watch=true&resourceVersion={version}&timeoutSeconds={seconds}"),
        JSON,
        events,
    )
}

const ALPHA: &str = "/api/v1/namespaces/default/pods?fieldSelector=metadata.name%3Dalpha";
const ALPHA_LOG: &str = "/api/v1/namespaces/default/pods/alpha/log?container=app";
const STAMP: &str = "2026-01-02T03:04:05.123Z";
const OVERLAP: &str = "sinceTime=2026-01-02T03%3A04%3A05.123Z&timestamps=true";
const ENDED: &str = r#"{"type":"MODIFIED","object":{"metadata":{"name":"alpha","resourceVersion":"9"},"status":{"phase":"Running","containerStatuses":[{"name":"app","state":{"terminated":{"exitCode":0}}}]}}}"#;

fn follow_start(body: &str) -> Vec<Exchange> {
    discovered([
        get(
            &format!("{PODS}/alpha"),
            JSON,
            r#"{"metadata":{"name":"alpha","resourceVersion":"7"},"spec":{"containers":[{"name":"app"}]},"status":{"phase":"Running"}}"#,
        ),
        get(
            &format!("{ALPHA_LOG}&tailLines=2&timestamps=true"),
            "*/*",
            body,
        ),
    ])
}

#[test]
fn follow_counts_equal_timestamp_occurrences_and_drains_a_terminated_container() {
    for second in ["same", "other"] {
        let first = format!("{STAMP} same\n");
        let both = format!("{first}{STAMP} {second}\n");
        let mut steps = follow_start(&first);
        steps.extend([
            watch(ALPHA, "7", 10, r#"{"type":"MODIFIED","object":{"metadata":{"name":"alpha","resourceVersion":"8"},"status":{"containerStatuses":[{"name":"side","state":{"terminated":{}}}]}}}"#),
            get(&format!("{ALPHA_LOG}&{OVERLAP}"), "*/*", &both),
            watch(ALPHA, "8", 10, ENDED),
            get(&format!("{ALPHA_LOG}&{OVERLAP}"), "*/*", &format!("{both}2026-01-02T03:04:06Z final\n")),
        ]);
        assert_eq!(
            success(&["logs", "alpha", "-f", "--tail=2"], LOGS, steps),
            format!("same\n{second}\nfinal\n")
        );
    }
}

#[test]
fn follow_warns_when_rotation_loses_overlap_and_keeps_new_occurrences() {
    let mut steps = follow_start(&format!("{STAMP} same\n"));
    let later = "2026-01-02T03:04:06Z same\n";
    steps.extend([
        watch(ALPHA, "7", 10, ENDED),
        get(&format!("{ALPHA_LOG}&{OVERLAP}"), "*/*", &later.repeat(2)),
    ]);
    let result = run(
        &[
            "logs",
            "alpha",
            "--follow",
            "-c",
            "app",
            "--tail=2",
            "--timestamps",
        ],
        LOGS,
        steps,
    );
    assert_eq!(result.status, 0);
    assert_eq!(
        result.stdout,
        format!("{STAMP} same\n{later}{later}").as_bytes()
    );
    assert_eq!(
        result.stderr,
        "Lost log overlap. Rotation may have left a gap.\n"
    );
}

#[test]
fn quiet_follow_stops_at_ten_requests_or_before_a_watch_would_overrun() {
    for (timeout, limit, watches, seconds, resume) in [
        ("--timeout=1m", "10-request limit", 3, 10, ""),
        ("--timeout=5s", "10-request limit", 3, 3, " --timeout=5s"),
        ("--timeout=1s", "1s timeout", 0, 0, " --timeout=1s"),
    ] {
        let mut steps = follow_start("");
        for _ in 0..watches {
            steps.push(watch(ALPHA, "7", seconds, ""));
            steps.push(get(&format!("{ALPHA_LOG}&timestamps=true"), "*/*", ""));
        }
        let result = run(
            &[
                "logs",
                "alpha",
                "--follow",
                "-c",
                "app",
                "--tail=2",
                "--context",
                "east",
                timeout,
            ],
            LOGS,
            steps,
        );
        assert_eq!(result.status, 0);
        assert!(result.stdout.is_empty());
        assert_eq!(
            result.stderr,
            format!(
                "Reached the {limit}. Continue (best effort) with kubectl logs alpha --follow -c app --tail=2{resume} --context east -n default\n"
            )
        );
    }
}

#[test]
fn follow_preserves_a_tighter_broker_refusal() {
    let harness = Harness::<Kubectl>::get(component())
        .settings(settings())
        .http_sequence(HOST, follow_start(""));
    let requests = harness.requests();
    let result = harness.call(LOGS, proposal(&["logs", "alpha", "-f", "--tail=2"], LOGS));
    assert!(matches!(
        result,
        Err(HarnessError::HttpExchange {
            step: 5,
            problem: HttpMismatch::Extra,
            failure: Some(_)
        })
    ));
    assert_eq!(requests().len(), 4);
}

#[test]
fn watch_resumes_after_expiry_without_repeating_unchanged_versions() {
    let collection = "/api/v1/pods?labelSelector=app%3Dapi&fieldSelector=status.phase%21%3DFailed";
    let list = |version: &str, east: &str, west: &str| {
        get(
            &format!("{collection}&limit=500"),
            JSON,
            &json!({"metadata":{"resourceVersion":version},"items":[
                {"metadata":{"name":"api","namespace":"east","resourceVersion":east}},
                {"metadata":{"name":"api","namespace":"west","resourceVersion":west}}
            ]})
            .to_string(),
        )
    };
    for embedded in [false, true] {
        let mut gone = watch(
            collection,
            "11",
            10,
            r#"{"kind":"Status","reason":"Expired","message":"old version"}"#,
        );
        if embedded {
            gone.1.body = br#"{"type":"ERROR","object":{"code":410,"reason":"Expired"}}"#.to_vec();
        } else {
            gone.1.status = 410;
        }
        let steps = discovered([
            list("10", "8", "9"),
            watch(
                collection,
                "10",
                10,
                r#"{"type":"MODIFIED","object":{"metadata":{"name":"api","namespace":"east","resourceVersion":"11"}}}"#,
            ),
            gone,
            list("20", "11", "19"),
            watch(
                collection,
                "20",
                10,
                r#"{"type":"DELETED","object":{"metadata":{"name":"api","namespace":"west","resourceVersion":"21"}}}
{"type":"ADDED","object":{"metadata":{"name":"new","namespace":"west","resourceVersion":"22"}}}
{"type":"BOOKMARK","object":{"metadata":{"resourceVersion":"23"}}}"#,
            ),
            watch(collection, "23", 10, ""),
            watch(collection, "23", 10, ""),
            watch(collection, "23", 10, ""),
        ]);
        let result = run(
            &[
                "get",
                "po",
                "-A",
                "-w",
                "-l",
                "app=api",
                "--field-selector=status.phase!=Failed",
            ],
            GET,
            steps,
        );
        assert_eq!(result.status, 0, "{}", result.stderr);
        assert_eq!(result.stdout,b"EVENT\tNAMESPACE\tNAME\tVERSION\nLIST\teast\tapi\t8\nLIST\twest\tapi\t9\nMODIFIED\teast\tapi\t11\nSYNC\twest\tapi\t19\nDELETED\twest\tapi\t21\nADDED\twest\tnew\t22\n");
        assert_eq!(
            result.stderr,
            "Watch expired (410 Gone). History may be missing. Refreshing from the API server.\nReached the 10-request limit. Continue (best effort) with kubectl get po --watch -l app=api --field-selector 'status.phase!=Failed' -A\n"
        );
    }
}

#[test]
fn watch_only_skips_the_list_and_watch_denials_keep_prior_output() {
    let collection = "/apis/lab.test/v2/namespaces/work/lanterns";
    for (flag, expected) in [
        ("--watch", "lantern.lab.test/red\nlantern.lab.test/blue\n"),
        ("--watch-only", "lantern.lab.test/blue\n"),
    ] {
        let mut denied = watch(
            collection,
            "12",
            10,
            r#"{"kind":"Status","reason":"Forbidden","message":"cannot watch lanterns"}"#,
        );
        denied.1.status = 403;
        let result = run(
            &["get", "ln", flag, "-o", "name", "-n", "work"],
            GET,
            discovered([
                get(
                    &format!("{collection}?limit=500"),
                    JSON,
                    r#"{"metadata":{"resourceVersion":"10"},"items":[{"metadata":{"name":"red","resourceVersion":"9"}}]}"#,
                ),
                watch(
                    collection,
                    "10",
                    10,
                    r#"{"type":"ADDED","object":{"metadata":{"name":"blue","resourceVersion":"12"}}}"#,
                ),
                denied,
            ]),
        );
        assert_eq!(result.status, 1);
        assert_eq!(result.stdout, expected.as_bytes());
        assert_eq!(
            result.stderr,
            "Error from server (Forbidden): cannot watch lanterns\n"
        );
    }
}

#[test]
fn watch_budget_includes_every_page_and_keeps_completed_pages() {
    let steps = discovered((0..8).map(|i| {
        let suffix = if i == 0 {
            String::new()
        } else {
            format!("&continue={i}")
        };
        let page = json!({
            "metadata":{"resourceVersion":"10","continue":(i+1).to_string()},
            "items":[{"metadata":{"name":format!("p{i}"),"resourceVersion":"9"}}]
        });
        get(
            &format!("{PODS}?limit=500{suffix}"),
            JSON,
            &page.to_string(),
        )
    }));
    let result = run(&["get", "pods", "-w", "-o", "name"], GET, steps);
    assert_eq!(result.status, 0);
    assert_eq!(
        result.stdout,
        b"pod/p0\npod/p1\npod/p2\npod/p3\npod/p4\npod/p5\npod/p6\npod/p7\n"
    );
    assert_eq!(
        result.stderr,
        "Reached the 10-request limit. Continue (best effort) with kubectl get pods --watch -o name -n default\n"
    );
}

const DEPLOY: &str = "/apis/apps/v1/namespaces/default/deployments";
const DEPLOY_WATCH: &str =
    "/apis/apps/v1/namespaces/default/deployments?fieldSelector=metadata.name%3Dapi";
const WAITING: &str = "Waiting for deployment \"api\" rollout to finish: 1 out of 2 new replicas have been updated...\n";

fn deployment(version: &str, status: Value) -> Value {
    json!({"metadata":{"name":"api","generation":1,"resourceVersion":version},"spec":{"replicas":2},"status":status})
}

fn pending() -> Exchange {
    get(
        &format!("{DEPLOY}/api"),
        JSON,
        &deployment("10", json!({"observedGeneration":1,"updatedReplicas":1})).to_string(),
    )
}

#[test]
fn rollout_waits_for_the_third_observation_and_stops_on_completion() {
    let update = |rv, status| json!({"type":"MODIFIED","object":deployment(rv,status)}).to_string();
    let result = success(
        &["rollout", "status", "deploy/api", "--timeout=30s"],
        GET,
        discovered([
            pending(),
            watch(
                DEPLOY_WATCH,
                "10",
                10,
                &update(
                    "11",
                    json!({"observedGeneration":1,"updatedReplicas":2,"availableReplicas":1}),
                ),
            ),
            watch(
                DEPLOY_WATCH,
                "11",
                10,
                &update(
                    "12",
                    json!({"observedGeneration":1,"updatedReplicas":2,"availableReplicas":2}),
                ),
            ),
        ]),
    );
    assert_eq!(
        result,
        format!(
            "{WAITING}Waiting for deployment \"api\" rollout to finish: 1 of 2 updated replicas are available...\ndeployment \"api\" successfully rolled out\n"
        )
    );
}

#[test]
fn rollout_stops_on_progress_deadline_timeout_or_request_limit() {
    let failed = deployment(
        "11",
        json!({"observedGeneration":1,"conditions":[{"type":"Progressing","reason":"ProgressDeadlineExceeded"}]}),
    );
    let event = json!({"type":"MODIFIED","object":failed}).to_string();
    let result = run(
        &["rollout", "status", "deploy/api"],
        GET,
        discovered([pending(), watch(DEPLOY_WATCH, "10", 10, &event)]),
    );
    assert_eq!(result.status, 1);
    assert_eq!(result.stdout, WAITING.as_bytes());
    assert_eq!(
        result.stderr,
        "deployment \"api\" exceeded its progress deadline\n"
    );
    for (timeout, limit, count, resume) in [
        ("--timeout=1s", "1s timeout", 0, " --timeout=1s"),
        ("--timeout=60s", "10-request limit", 7, ""),
    ] {
        let steps = discovered(
            std::iter::once(pending()).chain((0..count).map(|_| watch(DEPLOY_WATCH, "10", 10, ""))),
        );
        let result = run(&["rollout", "status", "deploy/api", timeout], GET, steps);
        assert_eq!(result.status, 1);
        assert_eq!(result.stdout, WAITING.as_bytes());
        assert_eq!(
            result.stderr,
            format!(
                "Reached the {limit}. Continue (best effort) with kubectl rollout status deploy/api{resume} -n default\n"
            )
        );
    }
}

#[test]
fn workload_follow_counts_selection_and_reserves_a_log_read_after_each_watch() {
    let mut steps = discovered([
        get(
            &format!("{DEPLOY}/api"),
            JSON,
            r#"{"spec":{"selector":{"matchLabels":{"app":"api"}}}}"#,
        ),
        get(
            &format!("{PODS}?labelSelector=app%3Dapi&limit=500"),
            JSON,
            r#"{"items":[{"metadata":{"name":"alpha","resourceVersion":"7"},"spec":{"containers":[{"name":"app"}]}}]}"#,
        ),
        get(
            &format!("{ALPHA_LOG}&tailLines=2&timestamps=true"),
            "*/*",
            &format!("{STAMP} ready\n"),
        ),
    ]);
    for _ in 0..2 {
        steps.push(watch(ALPHA, "7", 10, ""));
        steps.push(get(
            &format!("{ALPHA_LOG}&{OVERLAP}"),
            "*/*",
            &format!("{STAMP} ready\n"),
        ));
    }
    let result = run(&["logs", "deploy/api", "-f", "--tail=2"], LOGS, steps);
    assert_eq!(result.status, 0);
    assert_eq!(result.stdout, b"ready\n");
    assert_eq!(
        result.stderr,
        "Reached the 10-request limit. Continue (best effort) with kubectl logs deploy/api --follow --tail=2 -n default\n"
    );
}

#[test]
fn follow_and_rollout_surface_denied_watches_without_polling() {
    let denial = r#"{"type":"ERROR","object":{"kind":"Status","reason":"Forbidden","message":"cannot watch this resource","code":403}}"#;
    let mut steps = follow_start(&format!("{STAMP} first\n"));
    steps.push(watch(ALPHA, "7", 10, denial));
    let follow = run(&["logs", "alpha", "-f", "--tail=2"], LOGS, steps);
    assert_eq!(follow.stdout, b"first\n");
    let rollout = run(
        &["rollout", "status", "deploy/api"],
        GET,
        discovered([pending(), watch(DEPLOY_WATCH, "10", 10, denial)]),
    );
    assert_eq!(rollout.stdout, WAITING.as_bytes());
    for result in [follow, rollout] {
        assert_eq!(result.status, 1);
        assert_eq!(
            result.stderr,
            "Error from server (Forbidden): cannot watch this resource\n"
        );
    }
}

#[test]
fn completed_and_paused_rollouts_do_not_require_watch_access() {
    let args = ["rollout", "status", "deploy/api"];
    let mut object = deployment(
        "10",
        json!({"observedGeneration":1,"updatedReplicas":2,"availableReplicas":2}),
    );
    let read =
        |object: &Value| discovered([get(&format!("{DEPLOY}/api"), JSON, &object.to_string())]);
    assert_eq!(
        success(&args, GET, read(&object)),
        "deployment \"api\" successfully rolled out\n"
    );
    object["spec"]["paused"] = true.into();
    let result = run(&args, GET, read(&object));
    assert_eq!(result.status, 1);
    assert!(result.stdout.is_empty());
    assert_eq!(result.stderr, "deployment \"api\" is paused\n");
}

#[test]
fn expired_named_watches_refresh_before_reporting_completion() {
    let gone = |collection, version| {
        let mut response = watch(
            collection,
            version,
            10,
            r#"{"kind":"Status","reason":"Gone"}"#,
        );
        response.1.status = 410;
        response
    };
    let mut steps = follow_start("");
    steps.extend([
        gone(ALPHA,"7"),
        get(&format!("{PODS}/alpha"),JSON,r#"{"metadata":{"name":"alpha","resourceVersion":"10"},"status":{"phase":"Succeeded"}}"#),
        get(&format!("{ALPHA_LOG}&timestamps=true"),"*/*",&format!("{STAMP} done\n")),
    ]);
    let follow = run(&["logs", "alpha", "-f", "--tail=2"], LOGS, steps);
    assert_eq!(follow.stdout, b"done\n");
    let complete = deployment(
        "15",
        json!({"observedGeneration":1,"updatedReplicas":2,"availableReplicas":2}),
    );
    let rollout = run(
        &["rollout", "status", "deploy/api"],
        GET,
        discovered([
            pending(),
            gone(DEPLOY_WATCH, "10"),
            get(&format!("{DEPLOY}/api"), JSON, &complete.to_string()),
        ]),
    );
    assert_eq!(
        rollout.stdout,
        format!("{WAITING}deployment \"api\" successfully rolled out\n").as_bytes()
    );
    for result in [follow, rollout] {
        assert_eq!(result.status, 0);
        assert_eq!(
            result.stderr,
            "Watch expired (410 Gone). History may be missing. Refreshing from the API server.\n"
        );
    }
}

#[test]
fn zero_tail_primes_the_overlap_without_printing_history() {
    let line = format!("{STAMP} same\n");
    let steps = discovered([
        get(
            &format!("{PODS}/alpha"),
            JSON,
            r#"{"metadata":{"name":"alpha","resourceVersion":"7"}}"#,
        ),
        get(
            &format!("{ALPHA_LOG}&tailLines=1&sinceTime=1970-01-01T00%3A01%3A00Z&timestamps=true"),
            "*/*",
            &line,
        ),
        watch(ALPHA, "7", 10, ENDED),
        get(&format!("{ALPHA_LOG}&{OVERLAP}"), "*/*", &line.repeat(2)),
    ]);
    assert_eq!(
        success(
            &["logs", "alpha", "-f", "-c", "app", "--tail=0", "--since=1m"],
            LOGS,
            steps
        ),
        "same\n"
    );
}

const EXPIRED: &str =
    "Watch expired (410 Gone). History may be missing. Refreshing from the API server.\n";

fn expired_watch(path: &str, version: &str) -> Exchange {
    watch(
        path,
        version,
        10,
        r#"{"type":"ERROR","object":{"code":410}}"#,
    )
}

fn current_watch(path: &str, body: &str) -> Exchange {
    get(&format!("{path}&watch=true&timeoutSeconds=10"), JSON, body)
}

#[test]
fn unchanged_pod_after_expiry_watches_from_current_state() {
    let mut steps = follow_start("");
    steps.extend([
        expired_watch(ALPHA, "7"),
        get(
            &format!("{PODS}/alpha"),
            JSON,
            r#"{"metadata":{"name":"alpha","resourceVersion":"7"}}"#,
        ),
        get(&format!("{ALPHA_LOG}&timestamps=true"), "*/*", ""),
        current_watch(ALPHA, ENDED),
        get(
            &format!("{ALPHA_LOG}&timestamps=true"),
            "*/*",
            &format!("{STAMP} done\n"),
        ),
    ]);
    let result = run(&["logs", "alpha", "-f", "--tail=2"], LOGS, steps);
    assert_eq!(result.status, 0);
    assert_eq!(result.stdout, b"done\n");
    assert_eq!(result.stderr, EXPIRED);
}

#[test]
fn unchanged_rollout_after_expiry_ignores_stale_initial_watch_versions() {
    let initial = deployment("10", json!({"observedGeneration":1,"updatedReplicas":1}));
    let added = json!({"type":"ADDED","object":initial}).to_string();
    let complete = deployment(
        "20",
        json!({"observedGeneration":1,"updatedReplicas":2,"availableReplicas":2}),
    );
    let event = json!({"type":"MODIFIED","object":complete}).to_string();
    let result = run(
        &["rollout", "status", "deploy/api"],
        GET,
        discovered([
            pending(),
            expired_watch(DEPLOY_WATCH, "10"),
            pending(),
            current_watch(DEPLOY_WATCH, &added),
            current_watch(DEPLOY_WATCH, &format!("{added}\n{event}")),
        ]),
    );
    assert_eq!(result.status, 0);
    assert_eq!(
        result.stdout,
        format!("{WAITING}deployment \"api\" successfully rolled out\n").as_bytes()
    );
    assert_eq!(result.stderr, EXPIRED);
}

#[test]
fn quiet_follow_keeps_the_original_since_cutoff_until_the_first_line() {
    let cutoff = "sinceTime=1970-01-01T00%3A01%3A55Z&timestamps=true";
    let steps = discovered([
        get(
            &format!("{PODS}/alpha"),
            JSON,
            r#"{"metadata":{"name":"alpha","resourceVersion":"7"}}"#,
        ),
        get(&format!("{ALPHA_LOG}&tailLines=2&{cutoff}"), "*/*", ""),
        watch(ALPHA, "7", 10, ENDED),
        get(
            &format!("{ALPHA_LOG}&{cutoff}"),
            "*/*",
            "1970-01-01T00:02:02Z final\n",
        ),
    ]);
    assert_eq!(
        success(
            &["logs", "alpha", "-c", "app", "-f", "--tail=2", "--since=5s"],
            LOGS,
            steps
        ),
        "final\n"
    );
}

fn app_pod(version: &str, restarts: u64, id: &str) -> Value {
    json!({
        "metadata":{"name":"alpha","uid":"original","resourceVersion":version},
        "spec":{"containers":[{"name":"app"}]},
        "status":{"phase":"Running","containerStatuses":[{
            "name":"app","containerID":id,"restartCount":restarts,"state":{"running":{}}
        }]}
    })
}

fn app_start(first: &str) -> Vec<Exchange> {
    let mut steps = follow_start(first);
    steps[2].1.body = app_pod("7", 2, "runtime://old").to_string().into_bytes();
    steps
}

#[test]
fn follow_drains_the_selected_instance_after_restart_in_a_watch_or_refresh() {
    let mut replacement = app_pod("11", 3, "runtime://new");
    replacement["status"]["containerStatuses"][0]["lastState"] =
        json!({"terminated":{"containerID":"runtime://old","exitCode":1}});
    let event = json!({"type":"MODIFIED","object":replacement}).to_string();
    let mut id_only = replacement.clone();
    id_only["status"]["containerStatuses"][0]["restartCount"] = 2.into();
    let mut waiting = replacement.clone();
    waiting["status"]["containerStatuses"][0]["state"] =
        json!({"waiting":{"reason":"CrashLoopBackOff"}});
    waiting["status"]["containerStatuses"][0]["restartCount"] = 2.into();
    waiting["status"]["containerStatuses"][0]["containerID"] = Value::Null;
    for (updates, warning) in [
        (
            vec![watch(ALPHA, "7", 10, &format!("{ENDED}\n{event}"))],
            "",
        ),
        (vec![watch(ALPHA, "7", 10, &event)], ""),
        (
            vec![watch(
                ALPHA,
                "7",
                10,
                &json!({"type":"MODIFIED","object":id_only}).to_string(),
            )],
            "",
        ),
        (
            vec![watch(
                ALPHA,
                "7",
                10,
                &json!({"type":"MODIFIED","object":waiting}).to_string(),
            )],
            "",
        ),
        (
            vec![
                expired_watch(ALPHA, "7"),
                get(&format!("{PODS}/alpha"), JSON, &replacement.to_string()),
            ],
            EXPIRED,
        ),
    ] {
        let first = format!("{STAMP} one\n");
        let mut steps = app_start(&first);
        steps.extend(updates);
        steps.push(get(
            &format!("{ALPHA_LOG}&previous=true&{OVERLAP}"),
            "*/*",
            &format!("{first}2026-01-02T03:04:06Z crash\n"),
        ));
        let result = run(&["logs", "alpha", "-f", "--tail=2"], LOGS, steps);
        assert_eq!(result.status, 0);
        assert_eq!(result.stdout, b"one\ncrash\n");
        assert_eq!(result.stderr, warning);
    }
}

#[test]
fn follow_stops_when_the_selected_instance_is_no_longer_retained() {
    let mut reused = app_pod("11", 0, "runtime://new");
    reused["metadata"]["uid"] = "replacement".into();
    let mut different_previous = app_pod("11", 3, "runtime://new");
    different_previous["status"]["containerStatuses"][0]["lastState"] =
        json!({"terminated":{"containerID":"runtime://other"}});
    for pod in [
        app_pod("11", 4, "runtime://new"),
        reused,
        different_previous,
    ] {
        let mut steps = app_start("");
        steps.push(watch(
            ALPHA,
            "7",
            10,
            &json!({"type":"MODIFIED","object":pod}).to_string(),
        ));
        let result = run(&["logs", "alpha", "-f", "--tail=2"], LOGS, steps);
        assert_eq!(result.status, 0);
        assert!(result.stdout.is_empty());
        assert_eq!(
            result.stderr,
            "The selected container alpha/app is no longer retained. Final log lines may be missing.\n"
        );
    }
}

#[test]
fn deleted_pod_missing_final_logs_does_not_stop_other_streams_or_hide_denials() {
    let list = json!({"items":[
        {"metadata":{"name":"alpha","resourceVersion":"7"}},
        {"metadata":{"name":"beta","resourceVersion":"8"}}
    ]});
    let deleted =
        r#"{"type":"DELETED","object":{"metadata":{"name":"alpha","resourceVersion":"10"}}}"#;
    let beta_log = "/api/v1/namespaces/default/pods/beta/log?container=app&timestamps=true";
    for status in [404, 403] {
        let mut last = get(
            &format!("{ALPHA_LOG}&{OVERLAP}"),
            "*/*",
            if status == 404 {
                r#"{"kind":"Status","reason":"NotFound","message":"pod alpha is gone"}"#
            } else {
                r#"{"kind":"Status","reason":"Forbidden","message":"cannot read logs"}"#
            },
        );
        last.1.status = status;
        let mut steps = discovered([
            get(
                &format!("{PODS}?labelSelector=app%3Dapi&limit=500"),
                JSON,
                &list.to_string(),
            ),
            get(
                &format!("{ALPHA_LOG}&tailLines=2&timestamps=true"),
                "*/*",
                &format!("{STAMP} one\n"),
            ),
            get(
                &beta_log.replace("&timestamps", "&tailLines=2&timestamps"),
                "*/*",
                "",
            ),
            watch(ALPHA, "7", 10, &format!("{ENDED}\n{deleted}")),
            last,
        ]);
        if status == 404 {
            steps.extend([
                watch(
                    &ALPHA.replace("alpha", "beta"),
                    "8",
                    10,
                    &ENDED.replace("alpha", "beta"),
                ),
                get(beta_log, "*/*", &format!("{STAMP} two\n")),
            ]);
        }
        let result = run(
            &["logs", "-l", "app=api", "-c", "app", "-f", "--tail=2"],
            LOGS,
            steps,
        );
        if status == 404 {
            assert_eq!(result.status, 0);
            assert_eq!(result.stdout, b"one\ntwo\n");
            assert_eq!(
                result.stderr,
                "Error from server (NotFound): pod alpha is gone. Final log lines for alpha/app may be missing.\n"
            );
        } else {
            assert_eq!(result.status, 1);
            assert_eq!(result.stdout, b"one\n");
            assert_eq!(
                result.stderr,
                "Error from server (Forbidden): cannot read logs\n"
            );
        }
    }
}

#[test]
fn yaml_watch_separates_initial_and_changed_objects() {
    let list = r#"{"metadata":{"resourceVersion":"10"},"items":[{"metadata":{"name":"api","resourceVersion":"a"}}]}"#;
    let change =
        r#"{"type":"MODIFIED","object":{"metadata":{"name":"api","resourceVersion":"b"}}}"#;
    let steps = discovered(
        [
            get(&format!("{PODS}?limit=500"), JSON, list),
            watch(PODS, "10", 10, change),
        ]
        .into_iter()
        .chain((0..6).map(|_| watch(PODS, "b", 10, ""))),
    );
    let result = run(&["get", "pods", "-w", "-o", "yaml"], GET, steps);
    assert_eq!(result.status, 0);
    assert_eq!(result.stdout, b"---\nmetadata:\n  name: api\n  resourceVersion: a\n---\nmetadata:\n  name: api\n  resourceVersion: b\n");
    assert_eq!(
        result.stderr,
        "Reached the 10-request limit. Continue (best effort) with kubectl get pods --watch -o yaml -n default\n"
    );
}

#[test]
fn native_transport_errors_explain_the_cause_and_only_timeouts_exit_124() {
    use dekopon_provider_sdk::Failure;
    use dekopon_provider_sdk::provider::{HttpError, HttpErrorCode::*};

    for (code, expected, exit) in [
        (Dns, "Unable to connect to the server: no such host", 1),
        (
            Connect,
            "Unable to connect to the server: the connection was refused or the host is unreachable",
            1,
        ),
        (
            Tls,
            "Unable to connect to the server: the TLS handshake failed or its certificate isn't trusted",
            1,
        ),
        (Timeout, "The server didn't answer in time", 124),
        (
            Internal,
            "The connection to the server failed before a whole answer came (internal)",
            1,
        ),
        (ResponseTooLarge, "response exceeds the limit", 1),
    ] {
        let error = dekopon_kubectl_provider::Error::Transport(HttpError {
            code,
            message: "response exceeds the limit".into(),
        });
        assert_eq!(error.to_string(), expected);
        assert_eq!(error.code().status().get(), exit);
    }
}

fn failed_get(path: &str, accept: &str, status: u16, body: &str) -> Exchange {
    let mut step = get(path, accept, body);
    step.1.status = status;
    step
}

fn raw_failure(status: u16, headers: Vec<Header>, body: &str, exit: u8, message: &str) {
    let mut step = failed_get("/readyz", "*/*", status, body);
    step.1.headers = headers;
    let result = run(&["get", "--raw", "/readyz"], GET, vec![step]);
    assert_eq!(result.status, exit, "{}", result.stderr);
    assert!(result.stdout.is_empty());
    assert_eq!(result.stderr, format!("{message}\n"));
}

#[test]
fn protocol_failure_identifies_an_incomplete_response() {
    raw_failure(
        200,
        vec![Header::text("x".repeat(65536), "x").unwrap()],
        "",
        1,
        "The connection to the server failed before a whole answer came (protocol)",
    );
}

#[test]
fn rate_limits_preserve_status_and_report_only_the_supplied_wait() {
    let fallback = "Error from server (TooManyRequests): the server has received too many requests and has asked us to try again later";
    raw_failure(
        429,
        vec![Header::text("Retry-After", "Thu, 01 Jan 1970 00:02:05 GMT").unwrap()],
        "",
        75,
        &format!("{fallback}. Try again after 5 seconds"),
    );
    raw_failure(
        429,
        vec![Header::text("Retry-After", "invalid").unwrap()],
        r#"{"kind":"Status","details":{"retryAfterSeconds":5}}"#,
        75,
        &format!("{fallback}. Try again after 5 seconds"),
    );
    raw_failure(429, vec![], "", 75, fallback);
    raw_failure(
        429,
        vec![Header::text("Retry-After", "5").unwrap()],
        "",
        75,
        &format!("{fallback}. Try again after 5 seconds"),
    );
    raw_failure(
        429,
        vec![],
        r#"{"kind":"Status","reason":"Busy","message":"queue full","details":{"retryAfterSeconds":7}}"#,
        75,
        "Error from server (Busy): queue full. Try again after 7 seconds",
    );
    raw_failure(
        429,
        vec![Header::text("retry-after", "3").unwrap()],
        r#"{"kind":"Status","message":"slow down"}"#,
        75,
        "Error from server: slow down. Try again after 3 seconds",
    );
    raw_failure(
        429,
        vec![],
        r#"{"kind":"Status","message":"slow down"}"#,
        75,
        "Error from server: slow down",
    );
}

#[test]
fn responses_without_status_objects_explain_the_http_status_and_omit_html() {
    for (status, message) in [
        (
            401,
            "Error from server (Unauthorized): the server has asked for the client to provide credentials",
        ),
        (
            404,
            "Error from server (NotFound): the server could not find the requested resource",
        ),
        (
            503,
            "Error from server (ServiceUnavailable): the server is currently unable to handle the request",
        ),
        (
            504,
            "Error from server (Timeout): the server was unable to return a response in the time allotted, but may still be processing the request",
        ),
        (
            500,
            "Error from server: the server responded with the status code 500 but did not return more information",
        ),
    ] {
        raw_failure(status, vec![], "untyped error", 1, message);
    }
    raw_failure(
        502,
        vec![Header::text("Content-Type", "text/html").unwrap()],
        "<html>gateway failed</html>",
        1,
        "Error from server: the server responded with the status code 502 but did not return more information",
    );
}

#[test]
fn plain_errors_prefer_failed_checks_and_fit_one_bounded_line() {
    let plain = || vec![Header::text("Content-Type", "Text/Plain; charset=utf-8").unwrap()];
    for (body, reason) in [
        (
            "[+]ping ok\n[-]etcd failed: reason withheld\nreadyz check failed\n",
            "[-]etcd failed: reason withheld",
        ),
        (
            "[-]a failed\r\n[+]b ok\n[-]c failed",
            "[-]a failed [-]c failed",
        ),
        ("bad\tanswer\nsecond\u{1b}line", "bad answer second line"),
        (&"é".repeat(301), &format!("{}…", "é".repeat(300))),
    ] {
        raw_failure(
            500,
            plain(),
            body,
            1,
            &format!(
                "Error from server (InternalError): an error on the server (\"{reason}\") has prevented the request from succeeding"
            ),
        );
    }
}

#[test]
fn empty_resource_notices_use_the_scope_of_the_whole_list_and_leave_json_alone() {
    let empty = r#"{"items":[],"kind":"PodList"}"#;
    let table = r#"{"kind":"Table","columnDefinitions":[{"name":"Name"}],"rows":null}"#;
    for (args, steps, message) in [
        (
            vec!["get", "pods"],
            vec![get(
                &format!("{PODS}?includeObject=None&limit=500"),
                TABLE,
                table,
            )],
            "No resources found in default namespace.\n",
        ),
        (
            vec![
                "get",
                "pods",
                "-n",
                "work",
                "-o",
                "name",
                "--sort-by=.missing",
            ],
            vec![get("/api/v1/namespaces/work/pods?limit=500", JSON, empty)],
            "No resources found in work namespace.\n",
        ),
        (
            vec!["get", "pods", "-A", "-o", "name"],
            vec![get("/api/v1/pods?limit=500", JSON, empty)],
            "No resources found\n",
        ),
        (
            vec!["get", "nodes", "-o", "wide"],
            vec![get(
                "/api/v1/nodes?includeObject=None&limit=500",
                TABLE,
                empty,
            )],
            "No resources found\n",
        ),
        (
            vec!["get", "pods,nodes", "-o", "name"],
            vec![
                get(&format!("{PODS}?limit=500"), JSON, empty),
                get("/api/v1/nodes?limit=500", JSON, empty),
            ],
            "No resources found\n",
        ),
    ] {
        let result = run(&args, GET, discovered(steps));
        assert_eq!(result.status, 0);
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, message);
    }
    assert_eq!(
        success(
            &["get", "pods", "-o", "json"],
            GET,
            discovered([get(&format!("{PODS}?limit=500"), JSON, empty)])
        ),
        "{\n  \"items\": [],\n  \"kind\": \"PodList\"\n}\n"
    );
}

#[test]
fn empty_events_use_the_scope_after_filtering() {
    for (args, path, body, message) in [
        (
            vec!["events", "--types=Other"],
            "/api/v1/namespaces/default/events?limit=500",
            EVENTS,
            "No events found in default namespace.\n",
        ),
        (
            vec!["events", "-A"],
            "/api/v1/events?limit=500",
            r#"{"items":[]}"#,
            "No events found.\n",
        ),
        (
            vec!["events", "--for=node/worker"],
            "/api/v1/events?fieldSelector=involvedObject.kind%3DNode%2CinvolvedObject.name%3Dworker&limit=500",
            r#"{"items":[]}"#,
            "No events found.\n",
        ),
    ] {
        let result = run(&args, GET, discovered([get(path, JSON, body)]));
        assert_eq!(result.status, 0);
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, message);
    }
}

#[test]
fn named_get_refuses_ignored_selectors_and_unsortable_formats_before_object_reads() {
    let selector = "name cannot be provided when a selector is specified\n";
    let sort =
        "--sort-by can't sort resources given by name here. Leave out the names, or use -o json\n";
    for (args, message) in [
        (vec!["get", "pod", "api", "-l", "app=web"], selector),
        (
            vec!["get", "po/api", "--field-selector=status.phase=Running"],
            selector,
        ),
        (
            vec!["get", "pods", "a", "b", "--sort-by=.metadata.name"],
            sort,
        ),
        (
            vec![
                "get",
                "po/a",
                "po/b",
                "--sort-by=.metadata.name",
                "-o",
                "name",
            ],
            sort,
        ),
    ] {
        let result = run(&args, GET, discovered([]));
        assert_eq!(result.status, 1);
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, message);
    }
}

#[test]
fn sort_requires_a_match_in_nonempty_lists_in_every_format() {
    let list = || get(&format!("{PODS}?limit=500"), JSON, POD_LIST);
    for (flag, steps) in [
        (
            "wide",
            vec![
                get(
                    &format!("{PODS}?includeObject=None&limit=500"),
                    TABLE,
                    POD_TABLE,
                ),
                list(),
            ],
        ),
        (
            "wide",
            vec![get(
                &format!("{PODS}?includeObject=None&limit=500"),
                TABLE,
                POD_LIST,
            )],
        ),
        ("name", vec![list()]),
        ("json", vec![list()]),
    ] {
        let result = run(
            &["get", "po", "--sort-by=.spec.nme", "-o", flag],
            GET,
            discovered(steps),
        );
        assert_eq!(result.status, 1);
        assert!(result.stdout.is_empty());
        assert_eq!(
            result.stderr,
            "couldn't find any field with path \"{.spec.nme}\" in the list of objects\n"
        );
    }
}

#[test]
fn mixed_lists_sort_each_kind_when_any_kind_has_the_field() {
    let replicas = "--sort-by=.spec.replicas";
    let deployments = r#"{"items":[
        {"metadata":{"name":"large"},"spec":{"replicas":3}},
        {"metadata":{"name":"small"},"spec":{"replicas":1}}
    ]}"#;
    let table =
        |path: &str, body| get(&format!("{path}?includeObject=None&limit=500"), TABLE, body);
    let list = |path: &str, body| get(&format!("{path}?limit=500"), JSON, body);
    let deployment_table = r#"{"kind":"Table","columnDefinitions":[{"name":"Name","format":"name"}],"rows":[{"cells":["large"]},{"cells":["small"]}]}"#;
    for (args, steps, expected) in [
        (
            vec!["get", "pods,deployments", replicas],
            vec![
                table(PODS, POD_TABLE),
                list(PODS, POD_LIST),
                table(DEPLOY, deployment_table),
                list(DEPLOY, deployments),
            ],
            "NAME READY STATUS RESTARTS AGE pod/alpha 1/1 Running 0 2m pod/bravo 0/1 Pending 0 2m NAME deployment.apps/small deployment.apps/large",
        ),
        (
            vec!["get", "deployments,pods", replicas, "-o", "wide"],
            vec![table(DEPLOY, deployments), table(PODS, POD_LIST)],
            "NAME AGE deployment.apps/small <unknown> deployment.apps/large <unknown> NAME AGE pod/alpha <unknown> pod/bravo <unknown>",
        ),
        (
            vec!["get", "pods,deployments", replicas, "-o", "name"],
            vec![list(PODS, POD_LIST), list(DEPLOY, deployments)],
            "pod/alpha pod/bravo deployment.apps/small deployment.apps/large",
        ),
        (
            vec!["get", "deployments,pods", replicas, "-o", "name"],
            vec![list(DEPLOY, deployments), list(PODS, POD_LIST)],
            "deployment.apps/small deployment.apps/large pod/alpha pod/bravo",
        ),
    ] {
        let output = success(&args, GET, discovered(steps));
        assert_eq!(
            output.split_whitespace().collect::<Vec<_>>().join(" "),
            expected
        );
    }
}

#[test]
fn mixed_lists_report_a_missing_sort_field_once_after_reading_all_kinds() {
    let result = run(
        &["get", "po,deploy", "--sort-by=.spec.nme", "-o", "name"],
        GET,
        discovered([
            get(&format!("{PODS}?limit=500"), JSON, POD_LIST),
            get(
                &format!("{DEPLOY}?limit=500"),
                JSON,
                r#"{"items":[{"metadata":{"name":"api"}}]}"#,
            ),
        ]),
    );
    assert_eq!(result.status, 1);
    assert!(result.stdout.is_empty());
    assert_eq!(
        result.stderr,
        "couldn't find any field with path \"{.spec.nme}\" in the list of objects\n"
    );
}

#[test]
fn named_get_keeps_successes_and_reports_each_missing_name_once() {
    for output in ["wide", "name", "json"] {
        let table = output == "wide";
        let step = |name, status| {
            let suffix = if table { "?includeObject=None" } else { "" };
            let body = if status == 404 {
                json!({"kind":"Status","reason":"NotFound","message":format!("pods \"{name}\" not found")})
            } else {
                json!({"metadata":{"name":name}})
            };
            failed_get(
                &format!("{PODS}/{name}{suffix}"),
                if table { TABLE } else { JSON },
                status,
                &body.to_string(),
            )
        };
        let mut args = vec!["get", "pod", "c", "b", "a", "d", "-o", output];
        if output == "json" {
            args.push("--sort-by=.metadata.name");
        }
        let result = run(
            &args,
            GET,
            discovered([
                step("c", 200),
                step("b", 404),
                step("a", 200),
                step("d", 404),
            ]),
        );
        assert_eq!(result.status, 1);
        assert_eq!(
            result.stderr,
            "Error from server (NotFound): pods \"b\" not found\nError from server (NotFound): pods \"d\" not found\n"
        );
        match output {
            "wide" => assert_eq!(
                result.stdout,
                b"NAME   AGE\nc      <unknown>\na      <unknown>\n"
            ),
            "name" => assert_eq!(result.stdout, b"pod/c\npod/a\n"),
            _ => assert_eq!(
                serde_json::from_slice::<Value>(&result.stdout).unwrap()["items"],
                json!([{"metadata":{"name":"a"}},{"metadata":{"name":"c"}}])
            ),
        }
    }
}

#[test]
fn named_get_stops_at_a_rate_limit_after_printing_prior_rows() {
    let result = run(
        &["get", "po/a", "po/b", "po/c"],
        GET,
        discovered([
            get(
                &format!("{PODS}/a?includeObject=None"),
                TABLE,
                r#"{"metadata":{"name":"a"}}"#,
            ),
            failed_get(&format!("{PODS}/b?includeObject=None"), TABLE, 429, ""),
        ]),
    );
    assert_eq!(result.status, 75);
    assert_eq!(result.stdout, b"NAME   AGE\na      <unknown>\n");
    assert_eq!(
        result.stderr,
        "Error from server (TooManyRequests): the server has received too many requests and has asked us to try again later\n"
    );
}

#[test]
fn bare_not_found_continues_but_malformed_named_results_stop() {
    let result = run(
        &["get", "po/a", "po/b", "po/c", "po/d"],
        GET,
        discovered([
            failed_get(&format!("{PODS}/a?includeObject=None"), TABLE, 404, ""),
            get(
                &format!("{PODS}/b?includeObject=None"),
                TABLE,
                r#"{"metadata":{"name":"b"}}"#,
            ),
            get(&format!("{PODS}/c?includeObject=None"), TABLE, "{}"),
        ]),
    );
    assert_eq!(result.status, 1);
    assert_eq!(result.stdout, b"NAME   AGE\nb      <unknown>\n");
    assert_eq!(
        result.stderr,
        "Error from server (NotFound): the server could not find the requested resource\ninvalid Kubernetes response: name\n"
    );
}

#[test]
fn can_i_suggests_and_posts_an_explicit_subresource() {
    let hint = run(&["auth", "can-i", "get", "pods/log"], CAN_I, vec![]);
    assert_eq!(hint.status, 1);
    assert!(hint.stdout.is_empty());
    assert_eq!(
        hint.stderr,
        "for a subresource, use kubectl auth can-i get pods --subresource=log\n"
    );

    let body = json!({
        "apiVersion":"authorization.k8s.io/v1","kind":"SelfSubjectAccessReview",
        "spec":{"resourceAttributes":{"group":"","namespace":"work","resource":"pods","subresource":"log","verb":"get"}}
    });
    let mut review = get(
        "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews",
        JSON,
        r#"{"status":{"allowed":true}}"#,
    );
    review.0.method = method::POST.into();
    review.0 = review
        .0
        .with_header(Header::text("content-type", JSON).unwrap())
        .with_body(body.to_string());
    assert_eq!(
        success(
            &[
                "auth",
                "can-i",
                "get",
                "pods",
                "--subresource=log",
                "-n",
                "work"
            ],
            CAN_I,
            discovered([review])
        ),
        "yes\n"
    );
}

#[test]
fn follow_lists_only_unopened_containers_and_preserves_one_shot_options() {
    for (count, unread) in [
        (
            12,
            "api-7/web, api-8/web, api-9/web, api-10/web, api-11/web",
        ),
        (
            24,
            "api-7/web, api-8/web, api-9/web, api-10/web, api-11/web, api-12/web, api-13/web, api-14/web, api-15/web, api-16/web and 7 more",
        ),
    ] {
        let pods = (0..count).map(|i| {
            let phase = if i == 0 { "Succeeded" } else { "Running" };
            json!({"metadata":{"name":format!("api-{i}"),"resourceVersion":"1"},"status":{"phase":phase}})
        }).collect::<Vec<_>>();
        let mut steps = discovered([get(
            "/api/v1/namespaces/work/pods?labelSelector=app%3Dapi&limit=500",
            JSON,
            &json!({"items":pods}).to_string(),
        )]);
        steps.extend((0..7).map(|i| {
            let path = format!(
                "/api/v1/namespaces/work/pods/api-{i}/log?container=web&tailLines=2&timestamps=true"
            );
            get(&path, "*/*", &format!("{STAMP} {i}\n"))
        }));
        let result = run(
            &[
                "logs",
                "-l",
                "app=api",
                "-c",
                "web",
                "-f",
                "--tail=2",
                "--timeout=30s",
                "--context",
                "east",
                "-n",
                "work",
            ],
            LOGS,
            steps,
        );
        assert_eq!(result.status, 0);
        assert_eq!(result.stdout, b"0\n1\n2\n3\n4\n5\n6\n");
        assert_eq!(
            result.stderr,
            format!(
                "Reached the 10-request limit. Never read: {unread}. Read them with kubectl logs -l app=api -c web --tail=2 --context east -n work, or follow one pod at a time\n"
            )
        );
    }
}

#[test]
fn follow_counts_unopened_containers_within_a_pod() {
    let containers = (0..12)
        .map(|i| json!({"name":format!("c{i}")}))
        .collect::<Vec<_>>();
    let pod =
        json!({"metadata":{"name":"api","resourceVersion":"1"},"spec":{"containers":containers}});
    let mut steps = discovered([get(&format!("{PODS}/api"), JSON, &pod.to_string())]);
    steps.extend((0..7).map(|i| {
        get(
            &format!("{PODS}/api/log?container=c{i}&tailLines=1&sinceTime=1970-01-01T00%3A01%3A00Z&timestamps=true"),
            "*/*",
            "",
        )
    }));
    let result = run(
        &[
            "logs",
            "api",
            "--all-containers",
            "--tail=1",
            "--since=1m",
            "-f",
        ],
        LOGS,
        steps,
    );
    assert_eq!(result.status, 0);
    assert!(result.stdout.is_empty());
    assert_eq!(
        result.stderr,
        "Reached the 10-request limit. Never read: api/c7, api/c8, api/c9, api/c10, api/c11. Read them with kubectl logs api --all-containers --tail=1 --since=1m -n default, or follow one pod at a time\n"
    );
}

#[test]
fn incomplete_pod_selection_keeps_the_follow_continuation() {
    let steps = discovered((0..8).map(|i| {
        let suffix = if i == 0 {
            String::new()
        } else {
            format!("&continue={i}")
        };
        get(
            &format!("{PODS}?labelSelector=app%3Dapi&limit=500{suffix}"),
            JSON,
            &json!({"items":[],"metadata":{"continue":(i+1).to_string()}}).to_string(),
        )
    }));
    let result = run(&["logs", "-l", "app=api", "-f", "--tail=1"], LOGS, steps);
    assert_eq!(result.status, 0);
    assert!(result.stdout.is_empty());
    assert_eq!(
        result.stderr,
        "Reached the 10-request limit. Continue (best effort) with kubectl logs --follow -l app=api --tail=1 -n default\n"
    );
}

#[test]
fn watch_rate_limit_keeps_the_wait_without_retrying_or_reporting_an_empty_list() {
    let events = r#"{"type":"ERROR","object":{"kind":"Status","code":429,"message":"slow down.","details":{"retryAfterSeconds":6}}}"#;
    let result = run(
        &["get", "pods", "-w"],
        GET,
        discovered([
            get(
                &format!("{PODS}?limit=500"),
                JSON,
                r#"{"metadata":{"resourceVersion":"7"},"items":[]}"#,
            ),
            watch(PODS, "7", 10, events),
        ]),
    );
    assert_eq!(result.status, 75);
    assert!(result.stdout.is_empty());
    assert_eq!(
        result.stderr,
        "Error from server: slow down. Try again after 6 seconds\n"
    );
}

#[test]
fn missing_sort_field_does_not_hide_a_rate_limit_on_partial_json() {
    let result = run(
        &[
            "get",
            "po/a",
            "po/b",
            "po/c",
            "--sort-by=.missing",
            "-o",
            "json",
        ],
        GET,
        discovered([
            get(&format!("{PODS}/a"), JSON, r#"{"metadata":{"name":"a"}}"#),
            failed_get(
                &format!("{PODS}/b"),
                JSON,
                429,
                r#"{"kind":"Status","message":"slow down"}"#,
            ),
        ]),
    );
    assert_eq!(result.status, 75);
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap()["items"],
        json!([{"metadata":{"name":"a"}}])
    );
    assert_eq!(
        result.stderr,
        "couldn't find any field with path \"{.missing}\" in the list of objects\nError from server: slow down\n"
    );
}

#[test]
fn managed_fields_are_optional_only_in_json_and_yaml_output() {
    let pod = |name| json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":name,"managedFields":[{"manager":"writer"}]}});
    let object = pod("x").to_string();
    let list = json!({"items":[pod("x"),pod("y")]}).to_string();
    let path = format!("{PODS}/x");
    for format in ["json", "yaml"] {
        for (target, url, body, count) in [
            ("pod/x", path.clone(), &object, 1),
            ("pods", format!("{PODS}?limit=500"), &list, 2),
        ] {
            for show in [false, true] {
                let mut args = vec!["get", target, "-o", format];
                if show {
                    args.push("--show-managed-fields");
                }
                let output = success(&args, GET, discovered([get(&url, JSON, body)]));
                assert_eq!(
                    output.matches("managedFields").count(),
                    if show { count } else { 0 },
                    "{output}"
                );
                assert_eq!(output.matches("Pod").count(), count, "{output}");
            }
        }
    }
    for (format, expected) in [
        (
            "jsonpath={.metadata.managedFields}",
            r#"[{"manager":"writer"}]"#,
        ),
        (
            "custom-columns=MANAGER:.metadata.managedFields[0].manager",
            "MANAGER\nwriter\n",
        ),
    ] {
        assert_eq!(
            success(
                &["get", "pod/x", "-o", format],
                GET,
                discovered([get(&path, JSON, &object)])
            ),
            expected
        );
    }
    assert_eq!(
        success(
            &["get", "--raw", &path],
            GET,
            vec![get(&path, "*/*", &object)]
        ),
        object
    );
}

#[test]
fn watch_keeps_the_managed_fields_choice_through_refresh_and_continuation() {
    let pod = |version| json!({"metadata":{"name":"x","resourceVersion":version,"managedFields":[{"manager":"writer"}]}});
    let list = |version| {
        get(
            &format!("{PODS}?limit=500"),
            JSON,
            &json!({"metadata":{"resourceVersion":version},"items":[pod(version)]}).to_string(),
        )
    };
    let event = json!({"type":"MODIFIED","object":pod("two")}).to_string();
    for format in ["json", "yaml"] {
        for show in [false, true] {
            let mut args = vec!["get", "pods", "-w", "-o", format];
            let flag = if show {
                args.push("--show-managed-fields");
                " --show-managed-fields"
            } else {
                ""
            };
            let result = run(
                &args,
                GET,
                discovered([
                    list("one"),
                    watch(PODS, "one", 10, &event),
                    expired_watch(PODS, "two"),
                    list("three"),
                    watch(PODS, "three", 10, ""),
                    watch(PODS, "three", 10, ""),
                    watch(PODS, "three", 10, ""),
                    watch(PODS, "three", 10, ""),
                ]),
            );
            assert_eq!(result.status, 0, "{}", result.stderr);
            let output = String::from_utf8(result.stdout).unwrap();
            assert_eq!(
                output.matches("managedFields").count(),
                if show { 3 } else { 0 },
                "{output}"
            );
            for version in ["one", "two", "three"] {
                assert!(output.contains(version), "{output}");
            }
            assert_eq!(
                result.stderr,
                format!(
                    "Watch expired (410 Gone). History may be missing. Refreshing from the API server.\nReached the 10-request limit. Continue (best effort) with kubectl get pods --watch -o {format}{flag} -n default\n"
                )
            );
        }
    }
}

#[test]
fn describe_node_reads_events_with_both_uid_conventions_in_one_list() {
    let events = json!({"items":[
        {"involvedObject":{"kind":"Node","name":"worker","uid":"worker"},"message":"starting kubelet"},
        {"involvedObject":{"kind":"Node","name":"worker","uid":"abc"},"message":"node ready"}
    ]});
    let output = success(
        &["describe", "node", "worker"],
        GET,
        discovered([
            get(
                "/api/v1/nodes/worker",
                JSON,
                r#"{"metadata":{"name":"worker","uid":"abc"}}"#,
            ),
            get(
                "/api/v1/events?fieldSelector=involvedObject.kind%3DNode%2CinvolvedObject.name%3Dworker&limit=500",
                JSON,
                &events.to_string(),
            ),
        ]),
    );
    assert!(
        output.contains("starting kubelet") && output.contains("node ready"),
        "{output}"
    );
}

#[test]
fn whole_log_omits_tail_lines_even_when_following_and_smaller_tails_stop_locally() {
    let pod = r#"{"metadata":{"name":"alpha","resourceVersion":"7"},"spec":{"containers":[{"name":"app"}]}}"#;
    let read = || get(&format!("{PODS}/alpha"), JSON, pod);
    assert_eq!(
        success(
            &["logs", "alpha", "--tail=-1"],
            LOGS,
            discovered([read(), get(ALPHA_LOG, "*/*", "all\n")])
        ),
        "all\n"
    );
    assert_eq!(
        success(
            &["logs", "alpha", "--tail", "-1", "-f"],
            LOGS,
            discovered([
                read(),
                get(
                    &format!("{ALPHA_LOG}&timestamps=true"),
                    "*/*",
                    &format!("{STAMP} first\n")
                ),
                watch(ALPHA, "7", 10, ENDED),
                get(
                    &format!("{ALPHA_LOG}&{OVERLAP}"),
                    "*/*",
                    &format!("{STAMP} first\n{STAMP} last\n")
                ),
            ])
        ),
        "first\nlast\n"
    );
    for args in [
        &["logs", "alpha", "--tail=-2"][..],
        &["logs", "alpha", "-f", "--tail", "-2"],
    ] {
        let result = run(args, LOGS, vec![]);
        assert_eq!(result.status, 1);
        assert_eq!(
            result.stderr,
            "--tail must be greater than or equal to -1\n"
        );
    }
}

#[test]
fn named_top_reads_just_the_requested_metrics_object() {
    let pod = r#"{"metadata":{"name":"x"},"containers":[{"name":"app","usage":{"cpu":"1m","memory":"2Mi"}},{"name":"side","usage":{"cpu":"3m","memory":"5Mi"}}]}"#;
    let read = || {
        metrics(get(
            "/apis/metrics.k8s.io/v1beta1/namespaces/work/pods/x",
            JSON,
            pod,
        ))
    };
    assert_eq!(
        success(&["top", "pod", "x", "-n", "work"], GET, read()),
        "NAME   CPU(cores)   MEMORY(bytes)\nx      4m           7Mi\n"
    );
    assert_eq!(
        success(
            &["top", "pod", "x", "-n", "work", "--containers"],
            GET,
            read()
        ),
        "POD   NAME   CPU(cores)   MEMORY(bytes)\nx     app    1m           2Mi\nx     side   3m           5Mi\n"
    );
    assert_eq!(
        success(
            &["top", "node", "worker"],
            GET,
            metrics(get(
                "/apis/metrics.k8s.io/v1beta1/nodes/worker",
                JSON,
                r#"{"metadata":{"name":"worker"},"usage":{"cpu":"1","memory":"1Gi"}}"#
            ))
        ),
        "NAME     CPU(cores)   MEMORY(bytes)\nworker   1000m        1024Mi\n"
    );
    for kind in ["pod", "node"] {
        let result = run(&["top", kind, "x", "-l", "app=x"], GET, vec![]);
        assert_eq!(result.status, 1);
        assert_eq!(
            result.stderr,
            "only one of NAME or selector can be provided\n"
        );
    }
    let mut discovery = read();
    discovery.pop();
    let result = run(&["top", "pod", "x", "-A"], GET, discovery);
    assert_eq!(result.status, 1);
    assert_eq!(result.stderr, "select -n NAMESPACE for a named object\n");
}

fn both_targets(
    prefix: &[&str],
    resource: &str,
    name: &str,
    options: &[&str],
    cap: &str,
    steps: Vec<Exchange>,
) -> String {
    let joined = format!("{resource}/{name}");
    let one = [prefix, &[&joined], options].concat();
    let two = [prefix, &[resource, name], options].concat();
    let input = proposal(&one, cap);
    assert_eq!(input, proposal(&two, cap));
    let command = &input["command"][prefix[0]];
    if matches!(prefix[0], "describe" | "patch") {
        assert_eq!(command["resource"], resource);
        assert_eq!(command["name"], name);
    } else {
        let action = if prefix.len() == 2 {
            &command[prefix[1]]
        } else {
            command
        };
        assert_eq!(action["target"], joined);
    }
    let output = success(&one, cap, steps.clone());
    let other = if cap == CHANGE {
        changes::scoped(&two, cap, None, steps, false)
    } else {
        run(&two, cap, steps)
    };
    assert_eq!(other.status, 0, "{}", other.stderr);
    assert_eq!(other.stderr, "");
    assert_eq!(other.stdout, output.as_bytes());
    output
}

#[test]
fn both_target_spellings_preserve_read_proposals_and_requests() {
    let description = both_targets(
        &["describe"],
        "pod",
        "x",
        &[],
        GET,
        discovered([
            get(
                &format!("{PODS}/x"),
                JSON,
                r#"{"metadata":{"name":"x","uid":"abc"}}"#,
            ),
            get(
                "/api/v1/namespaces/default/events?fieldSelector=involvedObject.uid%3Dabc&limit=500",
                JSON,
                r#"{"items":[]}"#,
            ),
        ]),
    );
    assert!(description.contains("Events:"));
    let complete = deployment(
        "10",
        json!({"observedGeneration":1,"updatedReplicas":2,"availableReplicas":2}),
    );
    assert_eq!(
        both_targets(
            &["rollout", "status"],
            "deployment",
            "api",
            &[],
            GET,
            discovered([get(&format!("{DEPLOY}/api"), JSON, &complete.to_string())])
        ),
        "deployment \"api\" successfully rolled out\n"
    );
    assert_eq!(
        both_targets(
            &["rollout", "history"],
            "deployment",
            "api",
            &["-n", "work"],
            GET,
            history("deployments", "replicasets", json!([]))
        ),
        "REVISION   CHANGE-CAUSE\n"
    );
    let missing = run(&["rollout", "status", "deployment"], GET, vec![]);
    assert_eq!(missing.status, 1);
    assert_eq!(
        missing.stderr,
        "use TYPE/NAME or TYPE NAME, for example deployment/api\n"
    );
}

#[test]
fn ambiguous_rollout_targets_stop_before_discovery() {
    for args in [
        &["rollout", "restart", "deployment/api", "other"][..],
        &["rollout", "restart", "deployment", "api/other"],
        &["rollout", "restart", "deployment/"],
    ] {
        let result = run(args, CHANGE, vec![]);
        assert_eq!(result.status, 1);
        assert_eq!(
            result.stderr,
            "use TYPE/NAME or TYPE NAME, for example deployment/api\n"
        );
    }
}
