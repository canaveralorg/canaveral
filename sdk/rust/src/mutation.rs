//! How a request is dispatched, and what is known about a mutation afterwards.
//!
//! Once a mutation has been dispatched and no response has established its
//! outcome, the outcome stays unknown for that operation ID until a response
//! establishes it. Nothing else, such as a later refusal, a new error or the
//! end of the receipt window, replaces "unknown" with a definite error.
//!
//! ```text
//! not sent --dispatch--> unknown --establishing response--> established
//!                         ^    |   (2xx resolves; an established refusal is Error::Api)
//!                         +----+   408, 5xx, a transport failure, or a refusal that the
//!                                  daemon issued before it looked up the receipt
//! ```
//!
//! The daemon checks authentication, authorization and the cluster guards
//! before it looks up an operation's receipt, so such a refusal of a same-ID
//! retry says nothing about the earlier dispatch.

use crate::{
    backoff::{after, retry_after_delay, retry_delay, wait_until},
    client::{interpret, Call},
    transport::Request,
    ApiError, ApiResponse, CanaveralClient, Credentials, Error, ErrorCode, InvalidResponseError,
    TransportError,
};
use std::{
    fmt,
    time::{Duration, SystemTime},
};
use uuid::Uuid;

/// The daemon keeps operation receipts for 24 hours. The SDK replays only
/// inside that window.
pub(crate) const RECEIPT_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

/// Codes that establish a mutation's outcome when they answer a same-ID retry
/// after an earlier dispatch left the outcome unknown. A code belongs here
/// only if the daemon returns it solely from the receipt lookup or as a
/// rejection that it records in the receipt.
///
/// The API does not yet publish which codes meet that rule, and the daemon can
/// return `operation_conflict` for a replay whose node changed after the
/// earlier attempt committed. Until it does, the list is empty: only a 2xx
/// settles an unknown outcome.
const ESTABLISHING_CODES: &[ErrorCode] = &[];

/// Server errors that the API returns only before it starts a change: the SSH
/// route compares the host key before it authenticates, so nothing ran. They
/// answer the attempt that they refuse as definitely as a 4xx does.
const REFUSED_BEFORE_CHANGE: &[ErrorCode] = &[ErrorCode::SshHostKeyChanged];

/// Whether the API refused this attempt before it started the change. A
/// refusal like that still leaves an earlier attempt's outcome unknown.
pub fn refused_before_change(error: &ApiError) -> bool {
    (error.status != 408 && error.status < 500)
        || REFUSED_BEFORE_CHANGE.contains(&error.problem.code)
}

/// Whether a refusal of a same-ID retry settles an outcome that an earlier
/// dispatch left unknown.
pub fn establishes_outcome(error: &ApiError) -> bool {
    !matches!(error.status, 401 | 403 | 404 | 408 | 429 | 500..)
        && ESTABLISHING_CODES.contains(&error.problem.code)
}

/// Why a dispatched mutation's outcome is unknown, from the latest dispatch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UncertainReason {
    /// The API or a proxy answered 408.
    Timeout,
    /// A 5xx response, with or without a problem.
    Server,
    /// The connection failed, or the response was cut or unreadable.
    Transport,
    /// A same-ID retry was refused before the daemon looked up the receipt,
    /// for example because the session expired.
    Refused,
    /// The caller stopped waiting before an answer arrived.
    Interrupted,
}

/// A mutation was sent and its outcome is unknown: it may have committed.
#[derive(Clone)]
pub struct UncertainMutationError {
    /// The ID that names the change. A capability request has none: its
    /// channel and mutation number name it.
    pub operation_id: Option<Uuid>,
    pub reason: UncertainReason,
    /// The latest problem that the API reported for this operation. A later
    /// transport failure keeps it.
    pub api_error: Option<ApiError>,
    /// The latest response that did not match the contract.
    pub validation_error: Option<InvalidResponseError>,
    /// The replay is not sent before this time.
    pub retry_at: Option<SystemTime>,
    /// The failure of the latest attempt.
    pub cause: Error,
    call: Option<Call>,
}

impl UncertainMutationError {
    /// Whether [`UncertainMutationError::retry`] can send the request again.
    /// Sign-in, setup and sign-out cannot: read the state again instead.
    pub fn can_retry(&self) -> bool {
        self.call.is_some()
    }

    /// Send the exact request again, with the original operation ID,
    /// preconditions and body, no earlier than `retry_at`.
    pub async fn retry(&self) -> Result<ApiResponse, Error> {
        match &self.call {
            Some(call) => call.clone().send().await,
            None => Err(self.unsent("this operation cannot be replayed")),
        }
    }

    /// Like [`UncertainMutationError::retry`], after signing in again to the
    /// same account. The API keeps a receipt per account, so a replay under
    /// another account would be a new operation. Name the account that the
    /// original session belonged to: the SDK asks the API whom the new session
    /// belongs to and sends nothing else unless that is the account.
    ///
    /// A project key's receipts belong to that key, so only the original key
    /// can replay its operations: use [`UncertainMutationError::retry`].
    pub async fn retry_with(
        &self,
        credentials: Credentials,
        account: Uuid,
    ) -> Result<ApiResponse, Error> {
        let Some(call) = &self.call else {
            return Err(self.unsent("this operation cannot be replayed"));
        };
        if !(call.client.credentials.is_session() && credentials.is_session()) {
            return Err(self.unsent("only a session of the same account can replay"));
        }
        let me = match call
            .client
            .with_credentials(credentials.clone())
            .get_me()
            .send()
            .await
        {
            Ok(me) => me,
            Err(error) => return Err(self.unsent_because(error)),
        };
        if me.data["account"]["id"].as_str() != Some(account.to_string().as_str()) {
            return Err(self.unsent("the session belongs to another account"));
        }
        call.clone().credentials(credentials).send().await
    }

    /// Nothing was sent, so the outcome is still the one that this error
    /// reports.
    fn unsent(&self, reason: &'static str) -> Error {
        self.unsent_because(Error::InvalidRequest { reason })
    }

    fn unsent_because(&self, cause: Error) -> Error {
        Error::UncertainMutation(Box::new(Self {
            cause,
            ..self.clone()
        }))
    }
}

impl fmt::Debug for UncertainMutationError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("UncertainMutationError")
            .field("operation_id", &self.operation_id)
            .field("reason", &self.reason)
            .field("api_error", &self.api_error)
            .field("validation_error", &self.validation_error)
            .field("retry_at", &self.retry_at)
            .field("cause", &self.cause)
            .field("can_retry", &self.can_retry())
            .finish()
    }
}

impl fmt::Display for UncertainMutationError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("the Canaveral API mutation may have committed; its outcome is unknown")
    }
}

impl std::error::Error for UncertainMutationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// The outcome of a dispatched mutation that no response has established yet.
#[derive(Clone)]
struct Unknown {
    reason: UncertainReason,
    api_error: Option<ApiError>,
    validation_error: Option<InvalidResponseError>,
    cause: Error,
}

/// What the dispatches of one operation have shown so far. Clones of a call
/// share it, so it outlives a future that is dropped.
#[derive(Clone, Default)]
pub(crate) struct Progress {
    /// `None` while the operation certainly changed nothing.
    outcome: Option<Unknown>,
    first_sent: Option<SystemTime>,
    /// Every dispatch of any clone, so that an answer can tell whether another
    /// attempt was sent besides its own.
    dispatches: u64,
    failures: u32,
    retry_at: Option<SystemTime>,
}

impl Progress {
    pub fn may_have_committed(&self) -> bool {
        self.outcome.is_some()
    }

    fn in_window(&self, at: SystemTime) -> bool {
        self.first_sent
            .and_then(|sent| sent.checked_add(RECEIPT_WINDOW))
            .is_none_or(|end| at < end)
    }

    /// Record a dispatch before the daemon can receive it, and return its
    /// number.
    fn dispatch(&mut self) -> u64 {
        self.dispatches += 1;
        self.first_sent.get_or_insert_with(SystemTime::now);
        self.outcome.get_or_insert_with(|| Unknown {
            reason: UncertainReason::Interrupted,
            api_error: None,
            validation_error: None,
            cause: TransportError::ended().into(),
        });
        self.dispatches
    }

    fn unresolved(&mut self, reason: UncertainReason, error: Error, delay: Duration) {
        let (api_error, validation_error) = match &error {
            Error::Api(error) => (Some((**error).clone()), None),
            Error::InvalidResponse(error) => (None, Some(error.clone())),
            _ => (None, None),
        };
        let earlier = self.outcome.take();
        self.outcome = Some(Unknown {
            reason,
            api_error: api_error.or_else(|| earlier.as_ref()?.api_error.clone()),
            validation_error: validation_error
                .or_else(|| earlier.as_ref()?.validation_error.clone()),
            cause: error,
        });
        self.retry_at = Some(after(delay));
    }
}

/// One answer, without a decision on what it means for the operation.
enum Answer {
    Success(ApiResponse),
    /// The API answered and did not change anything in this dispatch.
    Refused(Box<ApiError>),
    /// The request may have taken effect.
    Unknown {
        reason: UncertainReason,
        error: Error,
        retry_after: Duration,
    },
}

async fn exchange(client: &CanaveralClient, request: &Request) -> Answer {
    let shared = &client.shared;
    let (status, error, retry_after) = match shared
        .transport
        .send(request, shared.max_response_bytes)
        .await
    {
        Err(failure) => (failure.status, failure.error, failure.retry_after),
        Ok(response) => {
            let status = response.status;
            match interpret(response) {
                Ok(response) => return Answer::Success(response),
                Err(Error::Api(error)) if refused_before_change(&error) => {
                    return Answer::Refused(error)
                }
                Err(error) => {
                    let retry_after = error.retry_after_header().map(str::to_owned);
                    (Some(status), error, retry_after)
                }
            }
        }
    };
    Answer::Unknown {
        reason: match status {
            Some(408) => UncertainReason::Timeout,
            Some(500..) => UncertainReason::Server,
            _ => UncertainReason::Transport,
        },
        error,
        retry_after: retry_after_delay(retry_after.as_deref()).unwrap_or_default(),
    }
}

/// Send a read. Reads carry no operation ID, so they never report an
/// uncertain outcome.
pub(crate) async fn read(call: &Call) -> Result<ApiResponse, Error> {
    let request = call.request();
    let mut retries = call.client.shared.read_retries;
    loop {
        match exchange(&call.client, &request).await {
            Answer::Success(response) => return Ok(response),
            Answer::Refused(error) => return Err(Error::Api(error)),
            Answer::Unknown {
                error, retry_after, ..
            } => {
                if retries == 0 || error.code() != Some(&ErrorCode::RequestTimeout) {
                    return Err(error);
                }
                retries -= 1;
                tokio::time::sleep(retry_after.max(retry_delay(0))).await;
            }
        }
    }
}

/// Send a mutation from the state that earlier sends of it left behind. Every
/// way out is a 2xx, a refusal that establishes the outcome, or
/// [`Error::UncertainMutation`].
pub(crate) async fn send(call: &Call) -> Result<ApiResponse, Error> {
    let request = call.request();
    let mut automatic = if call.replayable() {
        call.client.shared.mutation_retries
    } else {
        0
    };
    loop {
        let retry_at = call.progress().retry_at;
        if let Some(at) = retry_at {
            wait_until(at).await;
        }
        let dispatch = {
            let mut progress = call.progress();
            let replay = progress.may_have_committed();
            if replay && !(call.replayable() && progress.in_window(SystemTime::now())) {
                return Err(uncertain(call, &progress));
            }
            progress.dispatch()
        };
        match exchange(&call.client, &request).await {
            // The caller can still lose this answer, so a replay of it keeps
            // an unknown outcome until it succeeds too.
            Answer::Success(response) => return Ok(response),
            Answer::Refused(error) => {
                // Read the shared state as it is now: another clone may have
                // sent the operation while this answer was on its way.
                let mut progress = call.progress();
                let only = dispatch == 1 && progress.dispatches == 1;
                // A definite answer to the only dispatch settles the operation.
                // A refusal of one attempt never erases what another attempt
                // may have done, so it settles only this answer.
                if only {
                    *progress = Progress::default();
                    return Err(Error::Api(error));
                }
                if establishes_outcome(&error) {
                    return Err(Error::Api(error));
                }
                let delay = retry_after_delay(error.retry_after.as_deref()).unwrap_or_default();
                progress.unresolved(UncertainReason::Refused, Error::Api(error), delay);
                return Err(uncertain(call, &progress));
            }
            Answer::Unknown {
                reason,
                error,
                retry_after,
            } => {
                let mut progress = call.progress();
                let delay = retry_after.max(retry_delay(progress.failures));
                progress.failures += 1;
                progress.unresolved(reason, error, delay);
                if automatic == 0 || !progress.in_window(after(delay)) {
                    return Err(uncertain(call, &progress));
                }
                automatic -= 1;
            }
        }
    }
}

/// The only way out while the outcome is unknown. A replay resumes from the
/// same state.
fn uncertain(call: &Call, progress: &Progress) -> Error {
    let outcome = progress.outcome.clone().expect("a dispatched mutation");
    let now = SystemTime::now();
    let next = progress.retry_at.map_or(now, |at| at.max(now));
    Error::UncertainMutation(Box::new(UncertainMutationError {
        operation_id: call.sent_operation_id(),
        reason: outcome.reason,
        api_error: outcome.api_error,
        validation_error: outcome.validation_error,
        retry_at: progress.retry_at,
        cause: outcome.cause,
        call: (call.replayable() && progress.in_window(next)).then(|| call.clone()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeApi, FakeResponse};
    use serde_json::json;

    #[tokio::test(start_paused = true)]
    async fn nothing_is_replayed_after_the_receipt_window() {
        let api = FakeApi::new();
        let call = api
            .client()
            .create_organisation(Uuid::new_v4(), crate::Body::raw(json!({})));
        api.disconnect("createOrganisation");
        api.reply(
            "createOrganisation",
            FakeResponse::problem(503, "unavailable"),
        );
        let Err(Error::UncertainMutation(error)) = call.clone().send().await else {
            panic!("a lost answer settled the outcome");
        };
        assert!(error.can_retry());

        call.progress().first_sent = Some(SystemTime::now() - RECEIPT_WINDOW);
        let Err(Error::UncertainMutation(late)) = error.retry().await else {
            panic!("the end of the window settled the outcome");
        };
        assert!(!late.can_retry());
        assert_eq!(late.reason, UncertainReason::Server);
        assert_eq!(api.requests().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_key_change_settles_only_the_attempt_it_refuses() {
        let changed = || FakeResponse::problem(502, "ssh_host_key_changed");
        let api = FakeApi::new();
        let call = api
            .client()
            .create_organisation(Uuid::new_v4(), crate::Body::raw(json!({})));
        api.reply("createOrganisation", changed());
        let Err(Error::Api(error)) = call.clone().send().await else {
            panic!("the refusal before the change left the outcome unknown");
        };
        assert_eq!(error.status, 502);
        assert!(!call.may_have_committed());
        assert_eq!(api.requests().len(), 1, "the refusal was sent again");

        let call = api
            .client()
            .create_organisation(Uuid::new_v4(), crate::Body::raw(json!({})));
        api.disconnect("createOrganisation");
        api.reply("createOrganisation", changed());
        let Err(Error::UncertainMutation(error)) = call.clone().send().await else {
            panic!("a refusal of the replay settled the lost attempt");
        };
        assert_eq!(error.reason, UncertainReason::Refused);
        assert!(call.may_have_committed());
    }
}
