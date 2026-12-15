use super::{Failure, Options};
use canaveral_sdk::{
    ApiResponse, Body, Call, CanaveralClient, CapabilityCall, CapabilitySession, ClientOptions,
    Credentials, Error,
};
use futures_util::{stream, StreamExt};
use serde_json::{json, Value};
use std::{collections::HashMap, time::Duration};
use tokio::sync::Mutex;
use uuid::Uuid;

const MAX_API_BYTES: usize = 512 * 1024;
const MAX_LEASE_KEYS: usize = 32;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// The host decides whether to repeat a tool call, so the client never does.
pub(in crate::cli) fn limits(options: &mut ClientOptions) {
    options.timeout = REQUEST_TIMEOUT;
    options.max_response_bytes = Some(MAX_API_BYTES);
    options.read_retries = 0;
    options.mutation_retries = 0;
}

#[derive(Clone, Debug)]
pub(super) struct Problem {
    pub code: String,
    pub status: Option<u16>,
    pub operation_id: Option<Uuid>,
    pub api_code: Option<String>,
    pub retry_after: Option<u64>,
}

impl Problem {
    pub fn local(code: &str) -> Self {
        Self {
            code: code.into(),
            status: None,
            operation_id: None,
            api_code: None,
            retry_after: None,
        }
    }

    /// Report a failed call. `id` names a mutation; an ordered capability
    /// mutation has none, and the SDK reports its outcome as uncertain.
    fn from_error(error: Error, id: Option<Uuid>) -> Self {
        // The failure of the only attempt says more than that the outcome is
        // unknown.
        let (error, mutation, uncertain) = match error {
            Error::UncertainMutation(error) => (error.cause, true, true),
            error => (error, id.is_some(), false),
        };
        // The SDK answers with a bare refusal only when it settles the outcome.
        let definite = !uncertain
            && matches!(&error, Error::Api(error) if canaveral_sdk::refused_before_change(error));
        let (status, code, retry_after) = match &error {
            Error::Api(error) => (
                error.status,
                error.problem.code.as_str(),
                &error.retry_after,
            ),
            Error::InvalidResponse(error) if !(200..300).contains(&error.status) => {
                (error.status, "api_error", &error.retry_after)
            }
            Error::ResponseTooLarge { .. } if !mutation => {
                return Self::local("result_limit_exceeded")
            }
            _ if mutation => return Self::unknown(id),
            _ => return Self::transport(),
        };
        let code = if code.len() <= 64 && code.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
        {
            code
        } else {
            "api_error"
        };
        // A mutation that the API answered with 408 or a 5xx may have
        // committed.
        if mutation && matches!(status, 408 | 500..=599) && !definite {
            let mut problem = Self::unknown(id);
            problem.api_code = Some(code.into());
            problem.status = Some(status);
            return problem;
        }
        Self {
            code: code.into(),
            status: Some(status),
            operation_id: id,
            api_code: None,
            retry_after: retry_after.as_ref().and_then(|value| value.parse().ok()),
        }
    }

    /// Report a failed stream, whose frames must match the contract.
    fn from_stream(error: Error) -> Self {
        match error {
            Error::InvalidResponse(error) if matches!(error.status, 101 | 200..300) => {
                Self::local("invalid_api_response")
            }
            Error::IntegrityMismatch => Self::local("integrity_mismatch"),
            error => Self::from_error(error, None),
        }
    }

    fn transport() -> Self {
        Self::local("transport_unavailable")
    }

    /// A mutation was sent and no answer established its outcome.
    fn unknown(id: Option<Uuid>) -> Self {
        let mut problem = Self::local("outcome_unknown");
        problem.operation_id = id;
        problem
    }
}

type Result<T> = std::result::Result<T, Problem>;

struct Claim {
    operation_id: Uuid,
    generation: u64,
    session: Option<CapabilitySession>,
}

pub(super) struct Client {
    pub api: CanaveralClient,
    pub organisation: Uuid,
    pub project: Uuid,
    leases: Mutex<HashMap<(Uuid, Uuid), Claim>>,
}

impl Client {
    pub fn new(api: CanaveralClient, options: Options) -> std::result::Result<Self, Failure> {
        let key = std::env::var("CANAVERAL_MCP_PROJECT_KEY")
            .ok()
            .and_then(|key| Credentials::project_key(key).ok())
            .ok_or(crate::local(
                "CANAVERAL_MCP_PROJECT_KEY must contain a project key",
            ))?;
        Ok(Self {
            api: api.with_credentials(key),
            organisation: options.organisation,
            project: options.project,
            leases: Mutex::new(HashMap::new()),
        })
    }

    /// Read or change an environment. `id` names a change.
    pub async fn environment<R: 'static>(&self, call: Call<R>, id: Option<Uuid>) -> Result<Value> {
        let call = call.untyped();
        let call = match id {
            Some(id) => call.operation_id(id),
            None => call,
        };
        let response = call.await.map_err(|error| Problem::from_error(error, id))?;
        let clock = [
            ("logicalTime", response.logical_time),
            ("expiresAt", response.expires_at),
            ("remainingSeconds", response.remaining_seconds),
        ];
        let mut body = body(response);
        if !body.is_object() {
            return Err(match id {
                Some(_) => Problem::unknown(id),
                None => Problem::transport(),
            });
        }
        for (property, number) in clock {
            if let Some(number) = number {
                body[property] = json!(number);
            }
        }
        Ok(body)
    }

    async fn read(&self, request: Uuid) -> Result<Value> {
        let call = self
            .api
            .get_ephemeral(self.organisation, self.project, request);
        self.environment(call, None).await
    }

    pub async fn forget(&self, request: Uuid, state: &Value) {
        if let Some(generation) = state["generation"].as_u64() {
            self.leases
                .lock()
                .await
                .retain(|(id, _), claim| *id != request || claim.generation > generation);
        }
    }

    pub async fn status(&self, request: Uuid) -> Result<Value> {
        let state = self.read(request).await?;
        if request_ended(&state) {
            self.forget(request, &state).await;
        }
        Ok(state)
    }

    async fn sweep(&self, claims: Vec<((Uuid, Uuid), Uuid, u64)>) {
        // Poll at most one cache's worth of reads concurrently under the
        // normal HTTP timeout, with the cache unlocked.
        let checked = stream::iter(claims)
            .map(|(scope, operation_id, generation)| async move {
                let (request, lease) = scope;
                let ended = match self.read(request).await {
                    Ok(state) => lease_ended(&state, lease, generation),
                    Err(problem) => problem.code == "not_found",
                };
                ended.then_some((scope, operation_id))
            })
            .buffer_unordered(MAX_LEASE_KEYS)
            .collect::<Vec<_>>()
            .await;
        let mut leases = self.leases.lock().await;
        for (scope, operation_id) in checked.into_iter().flatten() {
            if leases
                .get(&scope)
                .is_some_and(|claim| claim.operation_id == operation_id)
            {
                leases.remove(&scope);
            }
        }
    }

    pub async fn target(&self, request: Uuid, lease: Uuid) -> Result<Target<'_>> {
        let mut leases = self.leases.lock().await;
        if leases.len() >= MAX_LEASE_KEYS && !leases.contains_key(&(request, lease)) {
            let claims = leases
                .iter()
                .map(|(scope, claim)| (*scope, claim.operation_id, claim.generation))
                .collect();
            drop(leases);
            self.sweep(claims).await;
            leases = self.leases.lock().await;
            if leases.len() >= MAX_LEASE_KEYS && !leases.contains_key(&(request, lease)) {
                return Err(Problem::local("lease_key_limit"));
            }
        }
        let claim = match leases.entry((request, lease)) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let resource = self.read(request).await?;
                let generation = resource["generation"]
                    .as_u64()
                    .ok_or_else(Problem::transport)?;
                entry.insert(Claim {
                    operation_id: Uuid::new_v4(),
                    generation,
                    session: None,
                })
            }
        };
        let session = match &claim.session {
            Some(session) => session.clone(),
            None => {
                let id = claim.operation_id;
                let issued = self
                    .api
                    .issue_lease_key(
                        self.organisation,
                        self.project,
                        request,
                        lease,
                        Body::raw(json!({"generation": claim.generation})),
                    )
                    .operation_id(id)
                    .await
                    .map_err(|error| Problem::from_error(error, Some(id)));
                match issued {
                    Ok(issued) => {
                        let key = issued.data["leaseKey"]
                            .as_str()
                            .and_then(|key| Credentials::lease_key(key.to_owned()).ok())
                            .ok_or_else(|| Problem::unknown(Some(id)))?;
                        let session = self.api.capability_session(
                            self.organisation,
                            self.project,
                            request,
                            lease,
                            key,
                        );
                        claim.session.insert(session).clone()
                    }
                    Err(problem) => {
                        if problem.code != "outcome_unknown"
                            && problem.code != "lease_key_claim_raced"
                        {
                            leases.remove(&(request, lease));
                        }
                        return Err(problem);
                    }
                }
            }
        };
        Ok(Target {
            client: self,
            scope: (request, lease),
            claim_id: claim.operation_id,
            session,
        })
    }
}

/// An answer without a body reads as an empty object.
fn body<R>(response: ApiResponse<R>) -> Value {
    match response.data {
        Value::Null => json!({}),
        body => body,
    }
}

fn lease_ended(state: &Value, lease: Uuid, generation: u64) -> bool {
    let Some(current_generation) = state["generation"].as_u64() else {
        return false;
    };
    if current_generation != generation {
        return current_generation > generation;
    }
    request_ended(state)
        || state["lease"]["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .is_some_and(|id| id != lease)
}

fn request_ended(state: &Value) -> bool {
    matches!(
        state["state"].as_str(),
        Some(
            "released"
                | "expired"
                | "preempted"
                | "destroyed"
                | "failed"
                | "cancelled"
                | "deadline_passed"
                | "refused"
        )
    ) || state["lease"]["endedAs"].is_string()
        || (state["lease"].is_object() && state["remainingSeconds"].as_u64() == Some(0))
}

/// Filter credential-shaped substrings in every response, including client IDs
/// and target text. Structured file bytes are checked before base64 encoding.
pub(super) fn redact(value: &mut Value) {
    match value {
        Value::String(text) => *text = redact_text(text),
        Value::Array(values) => values.iter_mut().for_each(redact),
        Value::Object(object) => {
            for (key, mut value) in std::mem::take(object) {
                redact(&mut value);
                object.insert(redact_text(&key), value);
            }
        }
        _ => {}
    }
}

fn redact_text(text: &str) -> String {
    const PREFIXES: [&[u8]; 3] = [b"cnv_key_", b"cnv_lease_", b"cnv_session_"];
    let mut output = String::with_capacity(text.len());
    let mut copied = 0;
    let mut priority = PREFIXES.len();
    for (index, byte) in text.bytes().enumerate() {
        if !byte.is_ascii_alphanumeric() && !matches!(byte, b'_' | b'-') {
            if priority < PREFIXES.len() {
                copied = index;
                priority = PREFIXES.len();
            }
        } else if byte == b'c' {
            // Preserve prefix precedence within each token: only an
            // earlier-priority marker starts a new replacement.
            if let Some(next) = PREFIXES[..priority]
                .iter()
                .position(|prefix| text.as_bytes()[index..].starts_with(prefix))
            {
                if priority == PREFIXES.len() {
                    output.push_str(&text[copied..index]);
                }
                output.push_str("[redacted]");
                priority = next;
            }
        }
    }
    if priority == PREFIXES.len() {
        output.push_str(&text[copied..]);
    }
    output
}

pub(super) struct Target<'a> {
    client: &'a Client,
    scope: (Uuid, Uuid),
    claim_id: Uuid,
    session: CapabilitySession,
}

impl Target<'_> {
    async fn evict_if_ended<T>(&self, result: Result<T>, lifecycle: bool) -> Result<T> {
        if result.as_ref().is_err_and(|problem| {
            // Lifecycle calls also return capability_lease_ended during
            // preemption notice, while other capabilities still work.
            problem.code == "not_found" || (!lifecycle && problem.code == "capability_lease_ended")
        }) {
            let mut leases = self.client.leases.lock().await;
            if leases
                .get(&self.scope)
                .is_some_and(|claim| claim.operation_id == self.claim_id)
            {
                leases.remove(&self.scope);
            }
        }
        result
    }

    pub async fn advertisement(&self) -> Result<Value> {
        let result = self.session.get_capabilities().await;
        let result = result
            .map(body)
            .map_err(|error| Problem::from_error(error, None));
        self.evict_if_ended(result, false).await
    }

    /// `id` names a mutation. The API takes it for a lifecycle operation, and
    /// `mutation` for any other.
    pub async fn invoke(
        &self,
        channel: Uuid,
        operation: &str,
        mutation: Option<u64>,
        arguments: Value,
        id: Option<Uuid>,
    ) -> Result<Value> {
        let call = self.session.invoke(CapabilityCall {
            channel,
            operation: operation.into(),
            mutation,
            arguments,
        });
        let call = match id {
            Some(id) => call.operation_id(id),
            None => call,
        };
        let result = call
            .await
            .map(body)
            .map_err(|error| Problem::from_error(error, id));
        self.evict_if_ended(result, operation.starts_with("lifecycle."))
            .await
    }

    pub async fn inspect(&self, channel: Uuid, arguments: Value) -> Result<Value> {
        let call = CapabilityCall {
            channel,
            operation: "commands.inspect".into(),
            mutation: None,
            arguments,
        };
        let result = self.session.request(call).await;
        self.evict_if_ended(result.map_err(Problem::from_stream), false)
            .await
    }

    pub async fn screenshot(&self, channel: Uuid, view: u64) -> Result<Vec<u8>> {
        let result = self.session.capture_display(channel, view).await;
        let result = result.map(|image| image.png).map_err(Problem::from_stream);
        self.evict_if_ended(result, false).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_sdk::ErrorCode;
    use canaveral_sdk::{ApiError, ApiOrigin, InvalidResponseError};

    #[tokio::test]
    async fn mcp_capability_lease_ended_evicts_except_during_lifecycle_notice() {
        let scope = (Uuid::new_v4(), Uuid::new_v4());
        let claim_id = Uuid::new_v4();
        let origin = ApiOrigin::new("http://127.0.0.1:1".parse().unwrap()).unwrap();
        let options = ClientOptions::new(origin, Credentials::anonymous());
        let api = CanaveralClient::new(options).unwrap();
        let id = Uuid::nil();
        let session = api.capability_session(id, id, id, id, Credentials::anonymous());
        let client = Client {
            api,
            organisation: id,
            project: id,
            leases: Mutex::new(HashMap::from([(
                scope,
                Claim {
                    operation_id: claim_id,
                    generation: 1,
                    session: Some(session.clone()),
                },
            )])),
        };
        let target = Target {
            client: &client,
            scope,
            claim_id,
            session,
        };
        // The API returns this same code for lifecycle calls during an active
        // preemption notice and for other capabilities when a lease has ended.
        let ended = Problem::local(ErrorCode::CapabilityLeaseEnded.as_str());
        for lifecycle in [true, false] {
            let result = target
                .evict_if_ended::<()>(Err(ended.clone()), lifecycle)
                .await;
            assert_eq!(result.unwrap_err().code, ended.code);
            assert_eq!(client.leases.lock().await.contains_key(&scope), lifecycle);
        }
    }

    #[test]
    fn mcp_preserves_stable_api_errors() {
        let operation = Uuid::from_u128(1);
        // Every code with every status that a refusal can carry.
        let statuses = [
            400, 401, 403, 404, 408, 409, 410, 412, 428, 429, 500, 502, 503,
        ];
        for (code, status) in ErrorCode::KNOWN
            .iter()
            .flat_map(|code| statuses.map(|status| (code, status)))
        {
            let error = || {
                Error::Api(Box::new(ApiError {
                    status,
                    problem: canaveral_sdk::Problem {
                        code: code.clone(),
                        title: None,
                        field: None,
                        detail: Some("arbitrary remote details".into()),
                    },
                    retry_after: Some("2".into()),
                    version: None,
                    leader: None,
                }))
            };
            let refusal = Problem::from_error(error(), None);
            assert_eq!(refusal.code, code.as_str());
            assert_eq!(refusal.status, Some(status));
            assert_eq!(refusal.retry_after, Some(2));

            let refusal = Problem::from_error(error(), Some(operation));
            // A host key change stops an SSH call before it authenticates.
            let definite = *code == ErrorCode::SshHostKeyChanged;
            if matches!(status, 408 | 500..=599) && !definite {
                assert_eq!(refusal.code, "outcome_unknown");
                assert_eq!(refusal.api_code.as_deref(), Some(code.as_str()));
                assert_eq!(refusal.retry_after, None);
            } else {
                assert_eq!(refusal.code, code.as_str());
            }
            assert_eq!(refusal.operation_id, Some(operation));
        }
    }

    #[tokio::test]
    async fn mcp_reports_a_stream_that_breaks_the_contract() {
        use canaveral_sdk::testing::{FakeApi, FakeResponse};
        let fake = FakeApi::new();
        let id = Uuid::from_u128(1);
        let session = fake
            .client()
            .capability_session(id, id, id, id, Credentials::anonymous());
        let inspect = || CapabilityCall {
            channel: id,
            operation: "commands.inspect".into(),
            mutation: None,
            arguments: json!({"handle": "h"}),
        };
        // A binary first message after a valid upgrade, and an HTTP answer
        // instead of an upgrade: the API broke its contract either way, and
        // repeating the call would not help.
        let server = fake.accept("streamCapabilities");
        server.send_binary(vec![1, 2, 3]);
        let binary = session.request(inspect()).await.unwrap_err();
        assert_eq!(Problem::from_stream(binary).code, "invalid_api_response");
        fake.reply("streamCapabilities", FakeResponse::new(200, json!("{")));
        let plain = session.request(inspect()).await.unwrap_err();
        assert_eq!(Problem::from_stream(plain).code, "invalid_api_response");
    }

    #[test]
    fn mcp_reports_unreadable_answers() {
        let operation = Some(Uuid::from_u128(1));
        let invalid = |status| {
            Error::InvalidResponse(InvalidResponseError {
                status,
                retry_after: Some("3".into()),
            })
        };
        let too_large = || Error::ResponseTooLarge { limit: 1 };
        let closed = || Error::Closed { code: Some(1000) };
        for (problem, code, api_code, status) in [
            (
                Problem::from_error(invalid(502), None),
                "api_error",
                None,
                Some(502),
            ),
            (
                Problem::from_error(invalid(502), operation),
                "outcome_unknown",
                Some("api_error"),
                Some(502),
            ),
            (
                Problem::from_error(invalid(504), operation),
                "outcome_unknown",
                Some("api_error"),
                Some(504),
            ),
            (
                Problem::from_error(invalid(200), None),
                "transport_unavailable",
                None,
                None,
            ),
            (
                Problem::from_error(invalid(200), operation),
                "outcome_unknown",
                None,
                None,
            ),
            (
                Problem::from_error(too_large(), None),
                "result_limit_exceeded",
                None,
                None,
            ),
            (
                Problem::from_error(too_large(), operation),
                "outcome_unknown",
                None,
                None,
            ),
            (
                Problem::from_stream(invalid(101)),
                "invalid_api_response",
                None,
                None,
            ),
            (
                Problem::from_stream(invalid(502)),
                "api_error",
                None,
                Some(502),
            ),
            (
                Problem::from_stream(too_large()),
                "result_limit_exceeded",
                None,
                None,
            ),
            (
                Problem::from_stream(Error::IntegrityMismatch),
                "integrity_mismatch",
                None,
                None,
            ),
            (
                Problem::from_stream(closed()),
                "transport_unavailable",
                None,
                None,
            ),
        ] {
            assert_eq!(problem.code, code);
            assert_eq!(problem.api_code.as_deref(), api_code, "{code}");
            assert_eq!(problem.status, status, "{code}");
        }
    }

    #[test]
    fn mcp_redacts_credential_shaped_output() {
        let mut reply = json!({"id":"cnv_key_example","result":{
            "cnv_lease_example":"before cnv_lease_example after cnv_session_example"
        }});
        redact(&mut reply);
        assert_eq!(
            reply,
            json!({"id":"[redacted]","result":{
                "[redacted]":"before [redacted] after [redacted]"
            }})
        );
    }

    #[test]
    fn mcp_redacts_dense_markers_in_one_pass() {
        let input = "cnv_key_ ".repeat(MAX_API_BYTES / 9);
        let start = std::time::Instant::now();
        assert_eq!(redact_text(&input), "[redacted] ".repeat(MAX_API_BYTES / 9));
        assert!(start.elapsed() < Duration::from_secs(2));

        assert_eq!(
            redact_text("βcnv_session_a-cnv_lease_b_cnv_key_c-cnv_session_d😃cnv_key_"),
            "β[redacted][redacted][redacted]😃[redacted]"
        );
    }
}
