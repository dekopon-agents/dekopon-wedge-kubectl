use dekopon_kubectl_provider::Kubectl;
use dekopon_provider_sdk::provider::{Header, Request, Response, method};
use dekopon_provider_sdk::{CommandRunOutcome, provider};
use dekopon_provider_sdk_testkit::{ComponentOutput, Harness, HarnessError, HttpMismatch, Native};
use serde_json::{Value, json};

const HOST: &str = "kubernetes.example.test";
const GET: &str = "kubectl.get";
const LOGS: &str = "kubectl.logs";
const CAN_I: &str = "kubectl.can-i";
const JSON: &str = "application/json";
const TABLE: &str = "application/json;as=Table;v=v1;g=meta.k8s.io,application/json";
const DISCOVERY: &str = "application/json;v=v2;g=apidiscovery.k8s.io;as=APIGroupDiscoveryList";
const PODS: &str = "/api/v1/namespaces/default/pods";
const POD_LIST: &str = include_str!("fixtures/pods.json");
const POD_TABLE: &str = include_str!("fixtures/table.json");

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
    let result = provider::command::<Kubectl>(&argv, false);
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
    let count = steps.len();
    let run = Harness::<Kubectl>::get(component())
        .clock(std::time::UNIX_EPOCH + std::time::Duration::from_secs(120))
        .settings(settings)
        .http_sequence(HOST, steps);
    let requests = run.requests();
    let result = run
        .call(cap, input)
        .expect("exact sequence of guest requests and responses");
    assert_eq!(result.http_calls.len(), count);
    for req in requests() {
        assert!(
            !req.guest
                .headers
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("authorization"))
        );
    }
    result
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
        [GET, LOGS, CAN_I]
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
}

#[test]
fn pod_output_matches_kubectl_v1_34_0() {
    for (flag, expected) in [
        (
            "",
            "NAME    READY   STATUS    RESTARTS   AGE\nalpha   1/1     Running   0          2m\nbravo   0/1     Pending   0          2m\n",
        ),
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
        &["apply", "-f", "-"],
        &["delete", "pod", "api"],
        &["exec", "api", "--", "true"],
        &["logs", "-f"],
        &["logs", "api", "--follow"],
        &["get", "-w"],
        &["get", "po", "--watch"],
        &["top"],
        &["explain"],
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
            json!({"group":"lab.test","resource":"lanterns","verb":"list","namespace":"work"}),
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

#[test]
fn context_selection_and_discovery_use_only_configured_origins() {
    let mut clusters = settings();
    clusters["contexts"]["west"] =
        json!({"server":"https://west.example.test","about":"Other cluster"});
    let list = invoke(
        GET,
        proposal(&["config", "get-contexts"], GET),
        clusters.clone(),
        vec![],
    );
    assert_eq!(list.status, 0);
    let output = String::from_utf8(list.stdout).unwrap();
    assert!(output.contains("east") && output.contains("Other cluster"));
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
