//! Real local websocket transport with synthetic, content-free usage facts.
use crate::config::CodexUsageSource;
use devcoordinator2_api::outcomes::{OutcomeEffort, OutcomeMeasurement, OutcomeRow};
use devcoordinator2_api::review::ReviewUsage;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tungstenite::Message;

pub(crate) const KEY: &str = "repo_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

pub(crate) struct MovingClock(pub(crate) Arc<std::sync::atomic::AtomicU64>);
impl crate::platform::Clock for MovingClock {
    fn now_utc(&self) -> time::OffsetDateTime {
        time::OffsetDateTime::from_unix_timestamp_nanos(
            i128::from(self.0.load(Ordering::SeqCst)) * 1_000_000,
        )
        .unwrap()
    }
}

#[derive(Clone, Default)]
pub(crate) struct ResponseGate(Arc<(Mutex<bool>, Condvar)>);

impl ResponseGate {
    pub(crate) fn wait(&self) {
        self.wait_for(Duration::from_secs(5));
    }

    pub(crate) fn wait_for(&self, timeout: Duration) {
        let (state, changed) = &*self.0;
        let (released, _) = changed
            .wait_timeout_while(state.lock().unwrap(), timeout, |released| !*released)
            .unwrap();
        assert!(*released, "fixture response was not explicitly released");
    }

    pub(crate) fn release_on_drop(&self) -> ResponseRelease {
        ResponseRelease(self.clone())
    }
}

pub(crate) struct ResponseRelease(ResponseGate);

impl ResponseRelease {
    pub(crate) fn release(self) {
        drop(self);
    }
}

impl Drop for ResponseRelease {
    fn drop(&mut self) {
        let (state, changed) = &*self.0.0;
        *state.lock().unwrap() = true;
        changed.notify_all();
    }
}

pub(crate) fn capability() -> Value {
    json!({"version":1,"supportedVersions":[1],"methods":["localUsage/summary","localUsage/repositoryIdentity"],"storage":"usage-v2","supportsWorkContextBindings":true,"supportsWorkstreamOutcomes":true,"snapshotRetentionMs":5000})
}

pub(crate) fn response(params: &Value, generated: u64, tokens: u64) -> Value {
    let mut value: Value = serde_json::from_str(include_str!(
        "../../../test-fixtures/usage-v2-bound-response.json"
    ))
    .unwrap();
    let key = params["repositoryKey"].as_str();
    value["generatedAt"] = json!(generated);
    value["snapshot"] = json!({"sourceWatermark":"usage-v2:7:10:10","generatedAt":generated,"generation":7,"watermark":10,"journalWatermark":10,"watermarkAtMs":generated,"updatedAtMs":generated,"freshness":"fresh","pendingEntries":0,"pendingCorrections":0,"refreshId":null});
    value["report"]["scope"] = json!({"type":if key.is_some(){"repository"}else{"all"},"id":key});
    value["report"]["timeRange"] = json!({"startMs":params["fromAt"],"endMs":params["toAt"]});
    for token in value["report"]["providerTokens"].as_array_mut().unwrap() {
        token["repositoryBucket"] = json!(key.unwrap_or(KEY));
        if matches!(
            token["category"].as_str(),
            Some("total_tokens" | "input_tokens")
        ) {
            token["measuredTokens"] = json!(tokens);
            token["exactTokens"] = json!(tokens);
        }
    }
    value["report"]["providerTokensByActivity"][0]["measuredTokens"] = json!(tokens);
    value["report"]["providerTokensByActivity"][0]["exactTokens"] = json!(tokens);
    let mut review: ReviewUsage = serde_json::from_value(value["review"].clone()).unwrap();
    review.totals.total_tokens = Some(tokens);
    let effort = OutcomeEffort {
        operations: 2,
        provider_total_tokens: OutcomeMeasurement {
            measured: tokens,
            exact: Some(tokens),
            unknown: 0,
        },
        ..Default::default()
    };
    review.outcomes.rows.clear();
    review.outcomes.totals = effort.clone();
    review.outcomes.unattributed = effort.clone();
    review.outcomes.attributed = OutcomeEffort::default();
    review.outcomes.unattributed_reasons = [("missing_work_context".into(), 2)].into();
    if let Some(bindings) = params["workContextBindings"].as_array()
        && let Some(binding) = bindings.iter().find(|b| b["operationId"] == "governed-op")
    {
        let context = &binding["workContext"];
        if context["threadId"] == "fixture-thread"
            && context["turnId"] == "fixture-turn"
            && let Some(outcome) = context["outcomeId"].as_str()
        {
            let stream = context["workstreamId"].as_str();
            if params["workstreamId"].is_null() || params["workstreamId"].as_str() == stream {
                let row_effort = OutcomeEffort {
                    operations: 1,
                    provider_total_tokens: OutcomeMeasurement {
                        measured: tokens - 15,
                        exact: Some(tokens - 15),
                        unknown: 0,
                    },
                    ..Default::default()
                };
                review.outcomes.attributed = row_effort.clone();
                review.outcomes.unattributed = OutcomeEffort {
                    operations: 1,
                    provider_total_tokens: OutcomeMeasurement {
                        measured: 15,
                        exact: Some(15),
                        unknown: 0,
                    },
                    ..Default::default()
                };
                review.outcomes.rows.push(OutcomeRow {
                    outcome_id: outcome.into(),
                    workstream_id: stream.map(str::to_owned),
                    kind: None,
                    title: None,
                    effort: row_effort,
                });
                review.outcomes.unattributed_reasons = [("missing_work_context".into(), 1)].into();
            }
        }
    }
    review.outcomes.total_rows = review.outcomes.rows.len();
    review.outcomes.next_cursor = None;
    review.outcomes.coverage = if review.outcomes.rows.is_empty() {
        "unavailable"
    } else {
        "partial"
    }
    .into();
    value["review"] = serde_json::to_value(review).unwrap();
    value
}

pub(crate) fn empty_response(params: &Value, generated: u64) -> Value {
    let mut value = response(params, generated, 0);
    let report = &mut value["report"];
    report["providerTokens"] = json!([]);
    report["providerTokenHours"] = json!([]);
    report["providerTokensByActivity"] = json!([]);
    report["counts"] = json!({"operations":0,"modelRequests":0,"tools":0});
    report["coverage"] = json!({"state":"unobserved","hasGaps":false});
    report["cost"] = json!({
        "basis":"api_equivalent","currency":"USD","status":"unavailable","processingTier":"unknown",
        "estimatedUsdMicros":null,"inputUsdMicros":null,"cachedInputUsdMicros":null,
        "cacheWriteUsdMicros":null,"outputUsdMicros":null,"reasoningUsdMicros":null,
        "inputTokens":0,"uncachedInputTokens":0,"cachedInputTokens":0,"cacheWriteTokens":0,
        "outputTokens":0,"reasoningTokens":0,"providerTotalTokens":0,
        "pricedObservations":0,"unknownObservations":0,"rateCardRefs":[],"unavailableReasons":{}
    });
    value["review"]["totals"]["total_tokens"] = Value::Null;
    value["review"]["activities"] = json!([]);
    value["review"]["outcomes"]["totals"] = json!(OutcomeEffort::default());
    value["review"]["outcomes"]["unattributed"] = json!(OutcomeEffort::default());
    value["review"]["outcomes"]["unattributedReasons"] = json!({});
    value
}

pub(crate) fn headline_response(params: &Value, generated: u64) -> Value {
    let mut value: Value = serde_json::from_str(include_str!(
        "../../../test-fixtures/usage-v2-token-headline-response.json"
    ))
    .unwrap();
    let key = params["repositoryKey"].as_str().unwrap_or(KEY);
    value["generatedAt"] = json!(generated);
    value["snapshot"]["generatedAt"] = json!(generated);
    value["snapshot"]["updatedAtMs"] = json!(generated);
    value["snapshot"]["watermarkAtMs"] = json!(generated - 1);
    value["report"]["scope"] = json!({"type":"repository","id":key});
    value["report"]["timeRange"] = json!({"startMs":params["fromAt"],"endMs":params["toAt"]});
    for token in value["report"]["providerTokens"].as_array_mut().unwrap() {
        token["repositoryBucket"] = json!(key);
    }
    value
}

pub(crate) struct Peer {
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
    children: Option<Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>>,
    pub requests: Arc<Mutex<Vec<Value>>>,
    pub source: CodexUsageSource,
}

impl Peer {
    pub(crate) fn start(
        root: &Path,
        home: &Path,
        respond: impl Fn(&Value) -> Value + Send + 'static,
    ) -> Self {
        Self::with_capability(root, home, Some(capability()), respond)
    }
    pub(crate) fn start_rpc(
        root: &Path,
        home: &Path,
        respond: impl Fn(&Value) -> Value + Send + 'static,
    ) -> Self {
        Self::with_reply_mode(root, home, Some(capability()), true, respond)
    }
    pub(crate) fn with_capability(
        root: &Path,
        home: &Path,
        cap: Option<Value>,
        respond: impl Fn(&Value) -> Value + Send + 'static,
    ) -> Self {
        Self::with_reply_mode(root, home, cap, false, respond)
    }
    pub(crate) fn with_capability_concurrent(
        root: &Path,
        home: &Path,
        cap: Option<Value>,
        respond: impl Fn(&Value) -> Value + Send + Sync + 'static,
    ) -> Self {
        Self::with_interleaved_messages(root, home, cap, Vec::new(), move |params| {
            Ok(respond(params))
        })
    }
    pub(crate) fn with_interleaved_messages(
        root: &Path,
        home: &Path,
        cap: Option<Value>,
        messages: Vec<Message>,
        respond: impl Fn(&Value) -> Result<Value, Value> + Send + Sync + 'static,
    ) -> Self {
        Self::with_identity(root, home, cap, messages, |_| Ok(Some(KEY.into())), respond)
    }

    pub(crate) fn with_identity(
        root: &Path,
        home: &Path,
        cap: Option<Value>,
        messages: Vec<Message>,
        identity: impl Fn(&Path) -> Result<Option<String>, Value> + Send + Sync + 'static,
        respond: impl Fn(&Value) -> Result<Value, Value> + Send + Sync + 'static,
    ) -> Self {
        Self::with_handshake(root, home, cap, messages, || true, identity, respond)
    }

    pub(crate) fn with_handshake(
        root: &Path,
        home: &Path,
        cap: Option<Value>,
        messages: Vec<Message>,
        handshake: impl Fn() -> bool + Send + Sync + 'static,
        identity: impl Fn(&Path) -> Result<Option<String>, Value> + Send + Sync + 'static,
        respond: impl Fn(&Value) -> Result<Value, Value> + Send + Sync + 'static,
    ) -> Self {
        Self::with_identity_response(
            root,
            home,
            cap,
            messages,
            handshake,
            move |path| {
                identity(path).map(|key| json!({"contractVersion":1,"source":"usage-v2","repositoryId":key,"formatVersion":3}))
            },
            respond,
        )
    }

    pub(crate) fn with_identity_response(
        root: &Path,
        home: &Path,
        cap: Option<Value>,
        messages: Vec<Message>,
        handshake: impl Fn() -> bool + Send + Sync + 'static,
        identity: impl Fn(&Path) -> Result<Value, Value> + Send + Sync + 'static,
        respond: impl Fn(&Value) -> Result<Value, Value> + Send + Sync + 'static,
    ) -> Self {
        let handshake = Arc::new(handshake);
        let resolver = Arc::new(identity);
        let messages = Arc::new(messages);
        std::fs::create_dir_all(home.join("usage-v2")).unwrap();
        std::fs::write(home.join("usage-v2/manifest.json"), "fixture-v3").unwrap();
        let socket = root.join("usage-api.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let ending = stop.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let children = Arc::new(Mutex::new(Vec::new()));
        let child_handles = children.clone();
        let observed = requests.clone();
        let peer_home = home.to_path_buf();
        let responder = Arc::new(respond);
        let worker = std::thread::spawn(move || {
            while !ending.load(Ordering::SeqCst) {
                let stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(e) => panic!("fixture accept: {e}"),
                };
                let cap = cap.clone();
                let peer_home = peer_home.clone();
                let observed = observed.clone();
                let responder = responder.clone();
                let resolver = resolver.clone();
                let handshake = handshake.clone();
                let messages = messages.clone();
                child_handles
                    .lock()
                    .unwrap()
                    .push(std::thread::spawn(move || {
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        if !handshake() {
                            // Withhold the upgrade until the client abandons the request.
                            // The socket timeout above bounds a broken client.
                            std::io::copy(&mut &stream, &mut std::io::sink()).unwrap();
                            return;
                        }
                        let mut ws = tungstenite::accept(stream).unwrap();
                        let init: Value =
                            serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
                        assert_eq!(init["method"], "initialize");
                        observed.lock().unwrap().push(init.clone());
                        let mut result = json!({"codexHome":peer_home});
                        if let Some(cap) = &cap {
                            result["localUsageAccounting"] = cap.clone();
                        }
                        ws.send(Message::Text(
                            json!({"id":init["id"],"result":result}).to_string().into(),
                        ))
                        .unwrap();
                        if ws.read().is_err() {
                            return;
                        }
                        while let Ok(request) = ws.read() {
                            if request.is_close() {
                                return;
                            }
                            let request: Value =
                                serde_json::from_str(request.to_text().unwrap()).unwrap();
                            observed.lock().unwrap().push(request.clone());
                            let identity = request["method"] == "localUsage/repositoryIdentity";
                            let response = if identity {
                                assert_eq!(request["params"]["contractVersion"], 1);
                                let path = Path::new(request["params"]["path"].as_str().unwrap());
                                assert!(path.is_absolute());
                                resolver(path)
                            } else {
                                assert_eq!(request["method"], "localUsage/summary");
                                assert_eq!(request["params"]["contractVersion"], 1);
                                if request["params"]["includeReview"] != true {
                                    assert_eq!(request["params"]["includeReview"], false);
                                    assert_eq!(
                                        cap.as_ref()
                                            .and_then(|cap| cap.get("supportsTokenHeadlines")),
                                        Some(&json!(true))
                                    );
                                }
                                responder(&request["params"])
                            };
                            for message in messages.iter() {
                                if ws.send(message.clone()).is_err() {
                                    return;
                                }
                            }
                            let reply = match response {
                                Ok(result) => json!({"id":request["id"],"result":result}),
                                Err(error) => json!({"id":request["id"],"error":error}),
                            };
                            if ws.send(Message::Text(reply.to_string().into())).is_err()
                                || !identity
                            {
                                return;
                            }
                        }
                    }));
            }
        });
        Self {
            stop,
            worker: Some(worker),
            children: Some(children),
            requests,
            source: CodexUsageSource {
                uid: rustix::process::getuid().as_raw(),
                codex_home: home.to_path_buf(),
                api_socket: Some(socket),
                executable: "/must-not-execute-retired-cli".into(),
            },
        }
    }
    pub(crate) fn with_reply_mode(
        root: &Path,
        home: &Path,
        cap: Option<Value>,
        raw_reply: bool,
        respond: impl Fn(&Value) -> Value + Send + 'static,
    ) -> Self {
        std::fs::create_dir_all(home.join("usage-v2")).unwrap();
        std::fs::write(home.join("usage-v2/manifest.json"), "fixture-v3").unwrap();
        let socket = root.join("usage-api.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let ending = stop.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let observed = requests.clone();
        let home = home.to_path_buf();
        let peer_home = home.clone();
        let worker = std::thread::spawn(move || {
            while !ending.load(Ordering::SeqCst) {
                let stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(e) => panic!("fixture accept: {e}"),
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut ws = tungstenite::accept(stream).unwrap();
                let init: Value =
                    serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
                assert_eq!(init["method"], "initialize");
                observed.lock().unwrap().push(init.clone());
                let mut result = json!({"codexHome":peer_home});
                if let Some(cap) = &cap {
                    result["localUsageAccounting"] = cap.clone();
                }
                ws.send(Message::Text(
                    json!({"id":init["id"],"result":result}).to_string().into(),
                ))
                .unwrap();
                if ws.read().is_err() {
                    continue;
                }
                let Ok(request) = ws.read() else { continue };
                let request: Value = serde_json::from_str(request.to_text().unwrap()).unwrap();
                observed.lock().unwrap().push(request.clone());
                let identity = request["method"] == "localUsage/repositoryIdentity";
                let response = if identity {
                    assert_eq!(request["params"]["contractVersion"], 1);
                    assert!(
                        PathBuf::from(request["params"]["path"].as_str().unwrap()).is_absolute()
                    );
                    json!({"contractVersion":1,"source":"usage-v2","repositoryId":KEY,"formatVersion":3})
                } else {
                    assert_eq!(request["method"], "localUsage/summary");
                    assert_eq!(request["params"]["contractVersion"], 1);
                    // A missing includeReview used to make every real review unattributed.
                    if request["params"]["includeReview"] != true {
                        assert_eq!(request["params"]["includeReview"], false);
                        assert_eq!(
                            cap.as_ref()
                                .and_then(|cap| cap.get("supportsTokenHeadlines")),
                            Some(&json!(true))
                        );
                    }
                    respond(&request["params"])
                };
                let reply = if raw_reply && !identity {
                    response
                } else {
                    json!({"id":request["id"],"result":response})
                };
                let _ = ws.send(Message::Text(reply.to_string().into()));
            }
        });
        Self {
            stop,
            worker: Some(worker),
            children: None,
            requests,
            source: CodexUsageSource {
                uid: rustix::process::getuid().as_raw(),
                codex_home: home,
                api_socket: Some(socket),
                executable: "/must-not-execute-retired-cli".into(),
            },
        }
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
        if let Some(children) = self.children.take() {
            for child in children.lock().unwrap().drain(..) {
                child.join().unwrap();
            }
        }
    }
}
