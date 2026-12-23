//! The words a person reads when something goes wrong: what happened, and what
//! to do. Every error of the SDK is turned into text here and nowhere else, so
//! the same refusal reads the same on every screen.

use std::borrow::Cow;

use canaveral_sdk::{stored::StoreError, ConfigError, Error, ErrorCode};

/// What happened, and what the person can do about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wording {
    pub what: Cow<'static, str>,
    pub then: Cow<'static, str>,
}

const fn w(what: &'static str, then: &'static str) -> Wording {
    Wording {
        what: Cow::Borrowed(what),
        then: Cow::Borrowed(then),
    }
}

/// Both a lone session file and a profile are set, which the command line tool
/// refuses too.
pub const SESSION_FILE_AND_PROFILE: Wording = w(
    "Set CANAVERAL_CORE_SESSION_FILE or CANAVERAL_CORE_PROFILE, not both.",
    "Unset one of them, then start the Console again.",
);

/// An account ID that is not one, refused before anything is sent.
pub const ACCOUNT_ID_INVALID: Wording = w(
    "That is not an account ID.",
    "Enter the account ID you got at setup.",
);

/// A new account without a name.
pub const DISPLAY_NAME_MISSING: Wording = w(
    "The new account needs a name.",
    "Enter the name that others see.",
);

/// A new account without a password.
pub const PASSWORD_MISSING: Wording = w(
    "The new account needs a password.",
    "Enter a new password twice.",
);

/// The new password and its repetition differ.
pub const PASSWORDS_DIFFER: Wording = w(
    "The two passwords are not the same.",
    "Enter the new password twice.",
);

/// A new profile under the name of one that exists.
pub const PROFILE_EXISTS: Wording = w(
    "A profile with this name exists.",
    "Choose another name, or remove that profile first.",
);

/// A new profile for an https address, without a certificate authority.
pub const PROFILE_CA_REQUIRED: Wording = w(
    "An https address needs the installation's certificate authority.",
    "Enter the path of its certificate file.",
);

/// The certificate authority file of a new profile cannot be read.
pub const PROFILE_CA_UNREADABLE: Wording = w(
    "The certificate authority file cannot be read.",
    "Check the path of the certificate file.",
);

/// The certificate authority file of a new profile is not a certificate.
pub const PROFILE_CA_INVALID: Wording = w(
    "The certificate authority file is not a certificate.",
    "Check the path of the certificate file.",
);

/// The profile in use cannot be removed while one of its requests is out.
pub const PROFILE_BUSY: Wording = w(
    "The Console is still waiting for this profile's installation.",
    "Wait for the answer, then remove the profile.",
);

/// A change was started while nobody is signed in.
pub const NOT_SIGNED_IN: Wording = w(
    "You are not signed in.",
    "Sign in on the Connection screen.",
);

/// An edit was started before the thing it changes was read.
pub const NOT_LOADED: Wording = w(
    "The Console has not read this yet.",
    "Wait until it shows, then make your change.",
);

/// A name field was left empty.
pub const NAME_MISSING: Wording = w("A name is needed.", "Enter a name.");

/// The first owner of a new organisation is not an account ID.
pub const FIRST_OWNER_INVALID: Wording = w(
    "The first owner is not an account ID.",
    "Enter the account ID of the person who will own the organisation.",
);

/// A setup credential that an account cannot accept. The API gives a used, an
/// expired, an unknown credential and one that sets up a new account the same
/// refusal, and so does the Console.
pub const INVITATION_REFUSED: Wording = w(
    "The installation did not accept this setup credential.",
    "It may be used, expired or meant to set up a new account. Ask for a new invitation, or set up an account on the Connection screen.",
);

/// An edit on a version that someone changed meanwhile. The Console has read
/// it again.
pub const REOPEN_CHANGED: Wording = w(
    "Someone changed this while you were editing it.",
    "Cancel this dialog and check the refreshed information before making a new change.",
);

pub const CHANGED_MEANWHILE: Wording = w(
    "Someone changed this while you were editing it.",
    "The Console has read it again. Make your change on the new version.",
);

/// A change whose answer was lost, and which the API keeps no receipt of, so
/// it cannot be sent again as itself. The Console has read the state again.
pub const CHANGE_UNCERTAIN: Wording = w(
    "The change may have been made, but its answer was lost.",
    "The Console has read it again. If the change is not there, make it again.",
);

/// A role that the installation does not define. The command line tool
/// refuses it too.
pub const ROLES_INVALID: Wording = w(
    "A role is not one the installation knows.",
    "Use control and the host roles vm, container, mobile-device, browser, model, volume, bucket, database, share, ingress and relay, separated by commas.",
);

/// Resource amounts that are not CPU millicores and three sizes.
pub const AMOUNTS_INVALID: Wording = w(
    "The amounts are not in the expected form.",
    "Write CPU millicores, memory, disk and GPU memory, separated by commas, such as 4000, 8 GiB, 100 GiB, 0 bytes.",
);

/// An edit that changes nothing, which the command line tool refuses too.
pub const NOTHING_CHANGED: Wording = w(
    "Nothing was changed.",
    "Change the name, the roles or a budget.",
);

/// A new node identity without its mesh public key.
pub const MESH_KEY_MISSING: Wording = w(
    "A mesh public key is needed.",
    "Enter the node's new mesh public key.",
);

/// A lifetime that is not a whole number of seconds.
pub const LIFETIME_INVALID: Wording = w(
    "The lifetime is not a whole number of seconds.",
    "Enter the seconds the token stays valid, or leave the field empty for the installation's default.",
);

/// The installation offers no address or authority that a node can join
/// through, so no join string can be made.
pub const JOIN_MATERIAL_INVALID: Wording = w(
    "The installation does not offer what a node needs to join.",
    "Check that a control node advertises an enrolment address, then try again.",
);

/// The Console could not make a random token.
pub const CREDENTIAL_UNAVAILABLE: Wording = w(
    "The Console could not make a token.",
    "Try again. If it happens again, this computer may not offer random numbers to programs.",
);

/// The join string would be larger than a node accepts.
pub const JOIN_STRING_TOO_LARGE: Wording = w(
    "The join string would be larger than a node accepts.",
    ASK_OPERATOR,
);

/// A prepared membership change that is not JSON.
pub const CHANGE_NOT_JSON: Wording = w(
    "The change is not valid JSON.",
    "Paste the change as the command canaveral node membership takes it.",
);

/// The control set has no intent to apply, archive or withdraw.
pub const NO_PENDING_INTENT: Wording = w(
    "No membership change is waiting.",
    "Prepare a change first.",
);

/// The control set has no checkpoint to archive.
pub const NO_CHECKPOINT_REQUIRED: Wording = w(
    "The waiting change needs no checkpoint.",
    "Apply the change instead.",
);

/// A placement query without an architecture.
pub const ARCHITECTURE_INVALID: Wording = w(
    "An architecture is needed, of at most 64 characters.",
    "Enter one, such as x86_64 or aarch64.",
);

/// A placement query whose role is not one host role.
pub const ROLE_INVALID: Wording = w(
    "The role is not a host role the installation knows.",
    "Enter one of vm, container, mobile-device, browser, model, volume, bucket, database, share, ingress and relay.",
);

/// A placement query whose bucket is neither permanent nor ephemeral.
pub const BUCKET_INVALID: Wording = w(
    "The bucket is neither permanent nor ephemeral.",
    "Enter permanent or ephemeral.",
);

/// A placement query whose CPU is not a whole number of millicores.
pub const CPU_INVALID: Wording = w(
    "The CPU is not a whole number of millicores.",
    "Enter millicores, such as 2000 for two CPUs.",
);

/// A size that is not a number of bytes, with or without a binary unit.
pub const SIZE_INVALID: Wording = w(
    "A size is not one the Console can read.",
    "Write a whole number of bytes, or a number with KiB, MiB, GiB or TiB, such as 8 GiB.",
);

/// An organisation ID that is not a UUID.
pub const ORGANISATION_ID_INVALID: Wording = w(
    "The organisation is not an organisation ID.",
    "Enter the organisation's ID, or leave the field empty.",
);

/// A node ID that is not a UUID.
pub const NODE_ID_INVALID: Wording = w(
    "The required node is not a node ID.",
    "Enter the node's ID, or leave the field empty.",
);

/// A yes-or-no field with something else in it.
pub const YES_NO_INVALID: Wording = w(
    "Failover takes yes or no.",
    "Enter yes or no, or leave the field empty for no.",
);

/// A form that needs one of its choices made, such as a role.
pub const CHOICE_MISSING: Wording = w("A choice is needed.", "Choose one of the options.");

/// A project that still holds something cannot be deleted.
pub const PROJECT_NOT_EMPTY: Wording = w(
    "This project is not empty.",
    "Remove what it still holds, such as its workloads, then delete it.",
);

/// A change that would leave an organisation without an owner.
pub const LAST_OWNER: Wording = w(
    "This is the organisation's last owner.",
    "Make another member an owner first.",
);

/// A change that would leave a project without an admin.
pub const LAST_PROJECT_ADMIN: Wording = w(
    "This is the project's last admin.",
    "Make someone else an admin first.",
);

/// A list of IDs that are not all UUIDs.
pub const IDS_INVALID: Wording = w(
    "Every ID in the list must be a UUID.",
    "Enter the IDs separated by commas, or leave the field empty.",
);

/// An image ID that is not a UUID.
pub const IMAGE_ID_INVALID: Wording = w(
    "The image ID is not a UUID.",
    "Enter the ID of an image of the installation.",
);

/// A stack ID that is not a UUID.
pub const STACK_ID_INVALID: Wording = w(
    "The stack ID is not a UUID.",
    "Enter the ID of the stack that is to manage it.",
);

/// A spec typed as JSON that is not a JSON object.
pub const SPEC_NOT_JSON: Wording = w(
    "The spec is not a JSON object.",
    "Paste the spec as the command line tool takes it in a file.",
);

/// A new spec typed as JSON that does not match the contract, or that has a
/// field this version does not know. The command line tool refuses it too.
pub const SPEC_UNKNOWN: Wording = w(
    "The spec does not match this kind of resource, or has a field this Console does not know.",
    "Check the spec against the contract, then try again.",
);

/// A database name that is not a DNS label, as the contract asks.
pub const DATABASE_NAME_INVALID: Wording = w(
    "A database name is 1 to 63 lowercase letters, digits and hyphens, and starts and ends with a letter or a digit.",
    "Enter a name such as orders or app-cache.",
);

/// A new database without an engine.
pub const ENGINE_MISSING: Wording = w(
    "A database needs an engine.",
    "Choose PostgreSQL or SQLite.",
);

/// A connection without a service chosen.
pub const SERVICE_MISSING: Wording = w(
    "No service is chosen.",
    "Choose the service of this project that the database is meant for.",
);

/// A connection to the service the database is already connected to.
pub const ALREADY_CONNECTED: Wording = w(
    "The database is already connected to that service.",
    "Choose another service, or close the dialog.",
);

/// A TCP port that is not between 1 and 65535.
pub const PORT_INVALID: Wording = w(
    "The port must be a whole number from 1 to 65535.",
    "Enter the port to listen on.",
);

/// An HTTPS route without a hostname.
pub const HOSTNAME_MISSING: Wording = w(
    "An HTTPS route needs its exact hostname.",
    "Enter a hostname, such as app.example.com.",
);

/// A backend whose service or ephemeral request ID is not a UUID.
pub const BACKEND_ID_INVALID: Wording = w(
    "The backend ID is not a UUID.",
    "Enter the ID of a service, or of an ephemeral request, of this project.",
);

/// A backend without a port.
pub const BACKEND_PORT_INVALID: Wording = w(
    "The backend needs a port: a service's port name, or a port number for an ephemeral request.",
    "Enter the port.",
);

/// A hostname claim without serving nodes.
pub const NODES_MISSING: Wording = w(
    "At least one serving node is needed, and every node ID must be a UUID.",
    "Enter the IDs of the ingress nodes, separated by commas.",
);

/// A publication whose binds do not read as NODE@ADDRESS.
pub const BINDS_INVALID: Wording = w(
    "Every bind must be a node ID and an IP address, as NODE@ADDRESS.",
    "Enter the binds separated by commas, such as a node ID, @ and 192.0.2.10.",
);

/// A renewal whose lifetime is not a whole number of seconds.
pub const SECONDS_INVALID: Wording = w(
    "The lifetime must be a whole number of seconds, more than zero.",
    "Enter how many seconds the lease should last from now.",
);

/// The text for a failed change to a member of an organisation, or to the
/// role of one.
pub fn describe_member_change(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::LastOwner) => LAST_OWNER,
        _ => describe_change(error),
    }
}

/// The text for a failed change to someone's project access.
pub fn describe_project_access_change(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::LastOwner) => LAST_PROJECT_ADMIN,
        _ => describe_change(error),
    }
}

/// The text for a failed deletion of a project.
pub fn describe_project_deletion(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::ParentNotEmpty) => PROJECT_NOT_EMPTY,
        _ => describe_change(error),
    }
}

/// The text for a failed change in a dialog: [`describe`], except where the
/// dialog has done something about it.
pub fn describe_change(error: &Error) -> Wording {
    match error {
        Error::UncertainMutation(uncertain) if !uncertain.can_retry() => CHANGE_UNCERTAIN,
        error if error.code() == Some(&ErrorCode::VersionConflict) => CHANGED_MEANWHILE,
        error => describe(error),
    }
}

/// The text for a failed acceptance of an invitation.
pub fn describe_invitation(error: &Error) -> Wording {
    match error.code() {
        Some(ErrorCode::InvalidCredentials) => INVITATION_REFUSED,
        _ => describe_change(error),
    }
}

/// The answer of a setup was lost, so the account may exist. The account ID
/// does not depend on the answer.
pub fn setup_uncertain(account_id: &str) -> Wording {
    Wording {
        what: "Setup may have finished.".into(),
        then: format!("Your account ID is {account_id}; try signing in.").into(),
    }
}

const TRY_AGAIN: &str = "Try again in a moment.";
const ASK_OPERATOR: &str = "Ask the operator of the installation to look at it.";

/// The text for a failed request.
pub fn describe(error: &Error) -> Wording {
    match error {
        Error::UncertainMutation(_) => w(
            "The change may have been made, but its answer was lost.",
            "Try again. The Console sends the same change, so it is not made twice.",
        ),
        Error::Api(api) => {
            let mut wording = code(&api.problem.code);
            // A rate limit says how long to wait. Only whole seconds are worth
            // reading. Other refusals keep their own advice, even with Retry-After.
            let wait = (api.problem.code == ErrorCode::RateLimited)
                .then(|| error.retry_after())
                .flatten()
                .filter(|wait| wait.as_secs() > 0);
            if let Some(wait) = wait {
                wording.then = match wait.as_secs() {
                    1 => "Try again in a second.".into(),
                    seconds => format!("Try again in {seconds} seconds.").into(),
                };
            }
            wording
        }
        Error::Transport(_) => w(
            "The Console could not reach the installation.",
            "Check that the installation is running and that this computer can reach it, then try again.",
        ),
        Error::InvalidResponse(_) => w(
            "The installation sent an answer the Console does not understand.",
            "Something between this computer and the installation may have answered instead. If it happens again, check that the Console and the installation are up to date.",
        ),
        Error::ResponseTooLarge { .. } => w(
            "The answer was larger than the Console accepts.",
            ASK_OPERATOR,
        ),
        Error::IntegrityMismatch => w(
            "An image from the machine arrived damaged.",
            TRY_AGAIN,
        ),
        Error::Closed { .. } => w(
            "The installation closed the connection.",
            TRY_AGAIN,
        ),
        // The SDK refused to send it, so the Console asked for something wrong.
        Error::InvalidRequest { .. } => w(
            "The Console could not send this request.",
            "This is a fault in the Console. Report it with what you were doing.",
        ),
    }
}

/// The text for a failed sign-in or sign-out. The API keeps no receipt of
/// them, so trying again is a new request and sending the same one again does
/// not apply: what matters is why the latest attempt failed.
pub fn describe_without_receipt(error: &Error) -> Wording {
    match error {
        Error::UncertainMutation(uncertain) => describe(&uncertain.cause),
        error => describe(error),
    }
}

/// The text for an address or certificate the SDK refused.
pub fn config(error: ConfigError) -> Wording {
    match error {
        ConfigError::InvalidOrigin => w(
            "The installation's address cannot be used.",
            "Use an https address, or an http address on this computer, without a path.",
        ),
        ConfigError::CaCertificateRequired => w(
            "An https address needs the installation's certificate authority.",
            "Set CANAVERAL_CORE_CA_CERT to the certificate file, as for the command line tool.",
        ),
        ConfigError::InvalidCaCertificate => w(
            "The certificate authority file is not a certificate.",
            "Check the file that CANAVERAL_CORE_CA_CERT names.",
        ),
        ConfigError::Unavailable => w(
            "The Console could not set up a secure connection.",
            "This is a fault in the Console. Report it with what you were doing.",
        ),
    }
}

/// The text for a session file that could not be used. `None` when there is
/// simply no session, which is not a problem.
pub fn store(error: StoreError) -> Option<Wording> {
    Some(match error {
        StoreError::NotSignedIn | StoreError::WrongOrigin => return None,
        StoreError::UnreadableSession => w(
            "The saved session cannot be read, or other users can read it.",
            "Sign in again with the canaveral command. It writes a file that only you can read.",
        ),
        StoreError::InvalidSession => w(
            "The saved session is damaged.",
            "Sign in again with the canaveral command.",
        ),
        StoreError::NoHome => w(
            "The Console cannot find your home folder.",
            "Start it from your own account, with HOME set.",
        ),
        StoreError::UnreadableCaCertificate => w(
            "The certificate authority file cannot be read.",
            "Check the file that CANAVERAL_CORE_CA_CERT names.",
        ),
        StoreError::UnsafeDirectory => w(
            "Another user can change the folder that holds the saved session.",
            "Make the folder yours alone, then sign in again with the canaveral command.",
        ),
        StoreError::Busy => w(
            "Another program is changing the saved session.",
            "Wait a moment and try again.",
        ),
        StoreError::InvalidProfileName => w(
            "The profile name is not valid.",
            "Use 1 to 64 lowercase letters, digits, hyphens or underscores, starting with a letter or a digit.",
        ),
        StoreError::UnreadableProfile => w(
            "The saved profile cannot be read or is damaged.",
            "Sign in again with the canaveral command.",
        ),
        StoreError::UnwritableSession | StoreError::UnremovableSession => w(
            "The Console could not save the session.",
            "Check that you can write to your home folder, then try again.",
        ),
        StoreError::UnwritableProfile => w(
            "The Console could not save the profile.",
            "Check that you can write to your home folder, then try again.",
        ),
        // Only reading a credential file reports this, which the Console does not do.
        StoreError::UnreadableCredential => w(
            "The Console could not use its saved session.",
            "Sign in again with the canaveral command.",
        ),
    })
}

/// The text for a refusal of the API.
pub fn code(code: &ErrorCode) -> Wording {
    known(code).unwrap_or_else(|| Wording {
        what: format!("The installation refused the request ({code}).").into(),
        then: "The Console does not know this refusal yet. Check that it is up to date.".into(),
    })
}

/// The wording of every code that this version of the SDK knows. A code
/// without wording fails a test, so none ships without it.
fn known(code: &ErrorCode) -> Option<Wording> {
    use ErrorCode::*;
    Some(match code {
        // Signing in and permissions.
        Unauthenticated => w("Your session has ended.", "Sign in again."),
        InvalidCredentials => w(
            "The installation did not accept these credentials.",
            "Check them, or sign in again.",
        ),
        Forbidden => w(
            "Your account may not do this.",
            "Ask an owner of the organisation or the operator for access.",
        ),
        OriginRejected => w(
            "The installation refused a request from this address.",
            "Use the address the installation is configured with.",
        ),
        NotFound => w(
            "This no longer exists, or your account cannot see it.",
            "Go back and load the list again.",
        ),
        // Requests that the Console should not send.
        InvalidRequest => w(
            "The installation refused the request as invalid.",
            "Check what you entered. If it looks right, report it with what you were doing.",
        ),
        MethodNotAllowed | UnsupportedMediaType | UpgradeRequired | PreconditionRequired => w(
            "The installation refused how the Console sent this request.",
            "Check that the Console and the installation are up to date.",
        ),
        PayloadTooLarge => w(
            "The request is larger than the installation accepts.",
            "Send less at once.",
        ),
        OperationConflict => w(
            "This change was already used for a different request.",
            "Start the change again.",
        ),
        // Edits and lists.
        VersionConflict => w(
            "Someone changed this while you were editing it.",
            "Load it again, then make your change on the new version.",
        ),
        AlreadyExists => w(
            "This already exists.",
            "Use another name or open the existing one.",
        ),
        ParentNotEmpty => w(
            "This still contains other things.",
            "Remove what it contains first.",
        ),
        LastOwner => w(
            "An organisation needs at least one owner.",
            "Make someone else an owner first.",
        ),
        MembershipFanoutExceeded => w(
            "Your name appears in too many places to change at once.",
            ASK_OPERATOR,
        ),
        FirstOwnerSetupComplete => w(
            "This organisation already has its first owner.",
            "Ask an owner for an invitation instead.",
        ),
        CursorExpired => w(
            "The list changed too much since it was loaded.",
            "Load the list again.",
        ),
        // Busy and unavailable.
        RequestTimeout => w("The installation took too long to answer.", TRY_AGAIN),
        RateLimited => w("Too many requests were sent in a short time.", TRY_AGAIN),
        ReceiptQuotaExceeded => w(
            "Your account has made too many changes in a short time.",
            TRY_AGAIN,
        ),
        Internal => w("The installation ran into a fault.", ASK_OPERATOR),
        Unavailable => w(
            "The installation cannot store changes right now.",
            TRY_AGAIN,
        ),
        ServiceClockUnavailable | EphemeralClockUnavailable => {
            w("The installation's clock is not settled yet.", TRY_AGAIN)
        }
        // The control nodes.
        ControlQuorumUnavailable => w(
            "Too few control nodes are reachable to make changes.",
            "Wait for the control nodes to come back, or ask the operator.",
        ),
        ControlLeaderRequired | VoterRequired | ControlLeaderAddressUnavailable => w(
            "This node cannot take the request: another control node leads the installation.",
            "Connect to the leading control node, or try again in a moment.",
        ),
        LossRetentionFull => w(
            "The installation is holding too much unconfirmed state to accept changes.",
            ASK_OPERATOR,
        ),
        MeshFenceCapacity => w(
            "The installation has reached a limit for mesh fencing records.",
            "Check the control node logs and report the capacity error to the Canaveral maintainers.",
        ),
        ControlMembershipRequired => w(
            "Control authority changes only through the control membership.",
            "Change the control membership instead.",
        ),
        ControlCheckpointRequired => w(
            "This change needs an archived control checkpoint first.",
            "Archive the checkpoint, then apply the change.",
        ),
        ControlLeafKeyInactive => w(
            "The replacement control key is not active yet.",
            "Activate the key, then try again.",
        ),
        LastControlNode => w(
            "An installation needs at least one control node.",
            "Make another node a control node first.",
        ),
        CertificateChangeForbidden => w(
            "Only a control node can change certificates.",
            "Make the change on a control node.",
        ),
        RecoveryKeySignatureInvalid => w(
            "The recovery key signature does not match the registered recovery key.",
            "Sign again with the installation recovery key.",
        ),
        RecoveryKeyNonceUsed => w(
            "This recovery key request was already used.",
            "Create a new request and sign it again.",
        ),
        UntrustedCertificateIssuer => w(
            "The certificate comes from a control node the installation does not trust.",
            ASK_OPERATOR,
        ),
        EnrolmentUnavailable => w(
            "No node offers enrolment right now.",
            "Check that a control node is running and reachable.",
        ),
        // Nodes.
        NodeIdentityInUse => w(
            "Another node already uses this identity.",
            "Give this node an identity of its own.",
        ),
        StaleIncarnation => w(
            "The node restarted while this was being changed.",
            "Load the node again, then try again.",
        ),
        NodeNotActive => w(
            "The node is not active.",
            "Wait until it is active, or choose another node.",
        ),
        NodeDraining => w("The node is being emptied.", "Choose another node."),
        NodeFenced => w(
            "The node is cut off from the cluster until it is confirmed safe.",
            "Choose another node, or ask the operator to recover it.",
        ),
        NoRole => w(
            "The node does not have the role this needs.",
            "Give the node the role, or choose another node.",
        ),
        RoleHasReservations => w(
            "Work still runs in this role on the node.",
            "Move or stop that work first.",
        ),
        NodeHasReservations => w(
            "Work still runs on the node.",
            "Move or stop that work first.",
        ),
        NodeHasDirectReservations => w(
            "Containers still run on the node outside an organisation's virtual machine.",
            "Move or stop those containers first.",
        ),
        ReservationLimitExceeded => w(
            "The node holds as many reservations as it can.",
            "Choose another node, or free a reservation.",
        ),
        AssignmentAlreadyReserved => w(
            "This is already reserved on another node.",
            "Release it there first.",
        ),
        // Placement and capacity.
        ArchitectureMismatch => w(
            "The node has another processor architecture.",
            "Choose a node with the architecture this needs.",
        ),
        PlatformMismatch => w(
            "The node's platform cannot run this.",
            "Choose a node with a platform that can.",
        ),
        NodeAffinityMismatch => w(
            "The node does not match where this must run.",
            "Choose a matching node, or change the requirement.",
        ),
        NodeExcluded => w(
            "The node is excluded from placement.",
            "Choose another node.",
        ),
        NodeTenancyMismatch => w(
            "The node does not serve this organisation or this kind of work.",
            "Choose another node, or change what the node serves.",
        ),
        NoEligibleNode => w(
            "No node can take this right now.",
            "Free capacity, add a node, or ask for less.",
        ),
        InsufficientCpu => w(
            "There is not enough processor capacity.",
            "Ask for less, or free capacity first.",
        ),
        InsufficientMemory => w(
            "There is not enough memory.",
            "Ask for less, or free capacity first.",
        ),
        InsufficientDisk => w(
            "There is not enough disk space.",
            "Ask for less, or free capacity first.",
        ),
        InsufficientGpuMemory => w(
            "There is not enough graphics memory.",
            "Ask for less, or free capacity first.",
        ),
        NodeOverCommitted => w(
            "The node already uses more than its capacity or budgets allow.",
            "Free capacity on the node, or raise its budgets.",
        ),
        MacosGuestLimit => w(
            "This Mac already runs two macOS machines, which is the most it may.",
            "Choose another Mac, or stop one of its macOS machines.",
        ),
        PreemptionRequired => w(
            "Placing this would mean stopping short-lived machines.",
            "Wait for them to end, or choose another node.",
        ),
        InsufficientFailoverReserve => w(
            "Too little capacity is kept free for a node failure.",
            "Free capacity, or lower what is kept in reserve.",
        ),
        FailoverReserveOccupied => w(
            "This would use the capacity kept free for a node failure.",
            "Free capacity elsewhere, or lower the reserve.",
        ),
        InvalidFailoverReserve => w(
            "The failover reserve is larger than the budget for short-lived machines.",
            "Lower the reserve, or raise that budget.",
        ),
        BudgetCpuExceeded => w(
            "The budgets ask for more processor capacity than the node has.",
            "Lower the budgets.",
        ),
        BudgetMemoryExceeded => w(
            "The budgets ask for more memory than the node has.",
            "Lower the budgets.",
        ),
        BudgetDiskExceeded => w(
            "The budgets ask for more disk space than the node has.",
            "Lower the budgets.",
        ),
        BudgetGpuMemoryExceeded => w(
            "The budgets ask for more graphics memory than the node has.",
            "Lower the budgets.",
        ),
        // Permanent resources.
        PermanentQuota => w(
            "This would go over the organisation's limit for permanent resources.",
            "Ask for less, or ask an owner to raise the limit.",
        ),
        PermanentBusy => w(
            "Earlier work on this resource has not finished.",
            "Wait for it to finish, then try again.",
        ),
        PermanentManagementConflict => w(
            "Who manages this resource is not settled.",
            "Settle its management first.",
        ),
        PermanentReportAuthority | PermanentReportStale | PermanentPlacementStale => w(
            "The resource moved or changed while this was sent.",
            "Load it again, then try again.",
        ),
        // Volumes.
        VolumeSizeInvalid => w("This is not a valid volume size.", "Choose another size."),
        VolumeShrink => w(
            "A volume cannot be made smaller.",
            "Choose a size at least as large as now.",
        ),
        VolumeTopologyUnsupported => w(
            "The volume's placement is not supported here.",
            "Choose another placement for the volume.",
        ),
        VolumeQuota => w(
            "This would go over the project's volume limit.",
            "Make it smaller, or ask an owner to raise the limit.",
        ),
        VolumeContribution => w(
            "The node cannot give this much space to volumes.",
            "Choose another node, or make it smaller.",
        ),
        VolumeReferenced => w(
            "A workload still uses this volume.",
            "Remove it from the workload first.",
        ),
        VolumeNotReady => w("A volume this needs is not ready yet.", TRY_AGAIN),
        VolumeWriterBusy => w(
            "Another workload is writing to this volume.",
            "Stop that workload first.",
        ),
        VolumeDetachHeld => w(
            "It is not yet confirmed that the volume was released.",
            "Wait for the confirmation, or clear the hold if the node is gone.",
        ),
        VolumeReportStale | VolumeReportAuthority => w(
            "The volume changed while this was sent.",
            "Load it again, then try again.",
        ),
        // Short-lived machines.
        EphemeralIntentConflict => w(
            "This request was already used for something different.",
            "Start a new request.",
        ),
        EphemeralTransition => w(
            "The request or lease cannot change this way from its current state.",
            "Load it again to see its state.",
        ),
        EphemeralQuota => w(
            "This would go over the limit for short-lived machines.",
            "Release one, or ask an owner to raise the limit.",
        ),
        EphemeralPolicyDenied => w(
            "This request is outside the policy for short-lived machines.",
            "Change the request, or ask an owner to change the policy.",
        ),
        EphemeralUnsatisfiable => w(
            "No node in the installation could ever fit this request.",
            "Ask for less, or add a node that can.",
        ),
        EphemeralAdmissionChanged => w("The queue changed while this was sent.", TRY_AGAIN),
        LeaseKeyClaimRaced => w(
            "Another request claimed the lease key at the same time.",
            TRY_AGAIN,
        ),
        LeaseKeyAlreadyIssued => w(
            "The key for this lease was already issued, and it is issued only once.",
            "Use the key you received, or start a new request.",
        ),
        // Reaching into a machine.
        CapabilityNotFound => w(
            "The machine has nothing by that name.",
            "Check the name or path.",
        ),
        CapabilityUnsupported => w(
            "The machine cannot do this.",
            "Use a machine that offers it.",
        ),
        CapabilityUnavailable | CapabilityChannelLost => {
            w("The connection to the machine is not available.", TRY_AGAIN)
        }
        CapabilityRemote => w(
            "The machine runs on another node.",
            "Connect through the node that runs it.",
        ),
        CapabilityBusy => w("The machine is handling as much as it can.", TRY_AGAIN),
        CapabilityLeaseEnded => w(
            "The lease on the machine has ended.",
            "Start a new request for a machine.",
        ),
        CapabilityPublishUncertain => w(
            "It is not certain that the upload was saved.",
            "Check the file on the machine, and upload it again if needed.",
        ),
        InvalidPath => w("The path is not valid on the machine.", "Check the path."),
        PermissionDenied => w(
            "The machine does not allow this.",
            "Check the permissions on the machine.",
        ),
        Conflict => w(
            "Something on the machine changed at the same time.",
            "Check the machine, then try again.",
        ),
        LimitExceeded => w("This is over a limit of the machine.", "Ask for less."),
        DisplaySizeExceeded => w(
            "The machine's screen is larger than the Console can show.",
            "Lower the machine's screen resolution.",
        ),
        IntegrityMismatch => w(
            "A file arrived different from how it was sent.",
            "Send it again.",
        ),
        Cancelled => w(
            "The operation on the machine was cancelled.",
            "Start it again if you still need it.",
        ),
        DeadlineExceeded => w(
            "The machine did not finish in time.",
            "Try again, or allow more time.",
        ),
        Io => w(
            "The machine could not read or write.",
            "Check the machine's disk, then try again.",
        ),
        SshHostKeyChanged => w(
            "The machine's SSH key changed since the last connection.",
            "Make sure it is the same machine before you connect again.",
        ),
        // Publishing ports.
        IngressRefreshRateTooLow => w(
            "The publication is refreshed too rarely.",
            "Refresh it at least four times every five seconds on each node.",
        ),
        IngressAlreadyPublished => w(
            "This route is already published.",
            "Change or withdraw the publication instead.",
        ),
        IngressInvalid => w("The publication is not valid.", "Check its settings."),
        IngressWildcardAddress
        | IngressLoopbackAddress
        | IngressMeshAddress
        | IngressProjectAddress
        | IngressAddressDenied => w(
            "A port cannot be published on that address.",
            "Choose another listener address.",
        ),
        IngressPortNotDelegated => w(
            "The project may not use this port.",
            "Choose a port the project was given, or ask the operator.",
        ),
        IngressPortTaken => w(
            "Something else already uses this port.",
            "Choose another port.",
        ),
        IngressRouteLimit => w(
            "The project publishes as many routes as it may.",
            "Withdraw one first, or ask for a higher limit.",
        ),
        IngressListenerLimit => w(
            "The node has as many listeners as it may.",
            "Choose another node, or withdraw a listener.",
        ),
        IngressAttachmentUnavailable | IngressPlatformUnavailable | IngressNodeUnavailable => w(
            "The node that publishes ports cannot take this now.",
            TRY_AGAIN,
        ),
        IngressWithdrawalPending => w(
            "It is not yet confirmed that the earlier listener was removed.",
            "Wait for the confirmation, then try again.",
        ),
        IngressClaimStale => w(
            "The publication changed while this was sent.",
            "Load it again, then try again.",
        ),
        // Project networks.
        HostProjectNetworkLimit => w(
            "The node is on as many project networks as it can be.",
            "Choose another node.",
        ),
        ProjectHostAddressesExhausted | ProjectHostSlicesExhausted => w(
            "The project's network has no free addresses here.",
            "Free addresses in the project, or choose another node.",
        ),
        ProjectNetworkPoolExhausted => w(
            "The installation has no free project networks.",
            ASK_OPERATOR,
        ),
        ProjectNetworkCleanupPending => w(
            "An earlier project network is still being removed.",
            TRY_AGAIN,
        ),
        // Hostnames.
        HostnameInvalid => w(
            "The hostname or listener setting is not valid.",
            "Check what you entered.",
        ),
        HostnameReserved => w(
            "That hostname is reserved.",
            "Use a hostname of your own domain.",
        ),
        HostnameVerificationLimited => w(
            "Hostnames were checked too often in a short time.",
            TRY_AGAIN,
        ),
        HostnameAlreadyClaimed => w(
            "This route or project already claims that hostname.",
            "Use the existing claim.",
        ),
        HostnameUnavailable => w("That hostname is not available.", "Use another hostname."),
        HostnameProofStale => w(
            "The DNS proof for this hostname is out of date.",
            "Check the DNS record, then verify the hostname again.",
        ),
        HostnameLimit => w(
            "The project has as many hostnames as it may.",
            "Remove one first, or ask for a higher limit.",
        ),
        HostnameConnectionLimit => w(
            "The hostname allows more connections than the project or node may have.",
            "Lower its connection limit.",
        ),
        HostnameProjectOrderLimit | HostnameInstallationOrderLimit => w(
            "Too many certificates are being ordered at once.",
            "Wait for current orders to finish.",
        ),
        HostnameOrderNotDue => w(
            "The certificate does not need renewing yet.",
            "Nothing needs to be done now.",
        ),
        HostnameOrderTransition | HostnameOrderPending => w(
            "An earlier certificate order has not finished.",
            "Wait for it to finish, then try again.",
        ),
        HostnameWrappingKeyUnavailable => w(
            "The key that protects certificates is not available.",
            ASK_OPERATOR,
        ),
        SharedWebListenerRequired => w(
            "The node needs a shared web listener for this.",
            "Reserve a shared web listener on the node first.",
        ),
        SharedWebListenerInUse => w(
            "Hostnames still use this shared web listener.",
            "Move or remove them first.",
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sentences(wording: &Wording) {
        for text in [&wording.what, &wording.then] {
            assert!(
                text.ends_with('.') && text.chars().next().unwrap().is_uppercase(),
                "{wording:?}"
            );
        }
    }

    /// One case per code that the SDK knows. A new code fails here until it
    /// has words of its own.
    #[test]
    fn every_known_code_has_wording() {
        let missing: Vec<_> = ErrorCode::KNOWN
            .iter()
            .filter(|code| known(code).is_none())
            .map(ErrorCode::as_str)
            .collect();
        assert_eq!(missing, Vec::<&str>::new(), "codes without wording");
        for code in ErrorCode::KNOWN {
            sentences(&code_text(code));
        }
    }

    fn code_text(error: &ErrorCode) -> Wording {
        code(error)
    }

    #[test]
    fn an_unknown_code_is_named_and_still_readable() {
        let wording = code(&ErrorCode::from("future_refusal"));
        assert!(wording.what.contains("future_refusal"));
        sentences(&wording);
    }

    #[test]
    fn store_and_address_problems_have_wording() {
        for error in [
            ConfigError::InvalidOrigin,
            ConfigError::CaCertificateRequired,
            ConfigError::InvalidCaCertificate,
            ConfigError::Unavailable,
        ] {
            sentences(&config(error));
        }
        assert_eq!(store(StoreError::NotSignedIn), None);
        assert_eq!(store(StoreError::WrongOrigin), None);
        for error in [
            StoreError::UnreadableSession,
            StoreError::InvalidSession,
            StoreError::NoHome,
            StoreError::UnreadableCaCertificate,
            StoreError::UnwritableSession,
            StoreError::UnremovableSession,
            StoreError::UnreadableCredential,
            StoreError::UnsafeDirectory,
            StoreError::Busy,
            StoreError::InvalidProfileName,
            StoreError::UnreadableProfile,
            StoreError::UnwritableProfile,
        ] {
            sentences(&store(error).unwrap());
        }
        for wording in [
            SESSION_FILE_AND_PROFILE,
            ACCOUNT_ID_INVALID,
            DISPLAY_NAME_MISSING,
            PASSWORD_MISSING,
            PASSWORDS_DIFFER,
            PROFILE_EXISTS,
            PROFILE_CA_REQUIRED,
            PROFILE_CA_UNREADABLE,
            PROFILE_CA_INVALID,
            PROFILE_BUSY,
            NOT_SIGNED_IN,
            NOT_LOADED,
            NAME_MISSING,
            FIRST_OWNER_INVALID,
            INVITATION_REFUSED,
            CHANGED_MEANWHILE,
            CHANGE_UNCERTAIN,
            CHOICE_MISSING,
            CREDENTIAL_UNAVAILABLE,
            PROJECT_NOT_EMPTY,
            LAST_OWNER,
            setup_uncertain("0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5"),
        ] {
            sentences(&wording);
        }
    }
}

#[cfg(test)]
mod other_failures {
    use canaveral_sdk::InvalidResponseError;

    use super::*;

    #[test]
    fn failures_without_a_code_have_wording() {
        for error in [
            Error::InvalidResponse(InvalidResponseError {
                status: 502,
                retry_after: None,
            }),
            Error::ResponseTooLarge { limit: 1 },
            Error::IntegrityMismatch,
            Error::Closed { code: None },
            Error::InvalidRequest { reason: "test" },
        ] {
            let wording = describe(&error);
            assert!(wording.what.ends_with('.') && wording.then.ends_with('.'));
        }
    }

    fn refused(status: u16, code: ErrorCode, retry_after: &str) -> Error {
        Error::Api(Box::new(canaveral_sdk::ApiError {
            status,
            problem: canaveral_sdk::Problem {
                code,
                title: None,
                field: None,
                detail: None,
            },
            retry_after: Some(retry_after.into()),
            version: None,
            leader: None,
        }))
    }

    #[test]
    fn a_rate_limit_says_how_long_to_wait() {
        let wording = describe(&refused(429, ErrorCode::RateLimited, "30"));
        assert_eq!(wording.then, "Try again in 30 seconds.");
        let wording = describe(&refused(429, ErrorCode::RateLimited, "1"));
        assert_eq!(wording.then, "Try again in a second.");
    }

    #[test]
    fn other_refusals_keep_their_advice_with_retry_after() {
        for (status, code) in [
            (503, ErrorCode::Unavailable),
            (503, ErrorCode::ControlLeaderRequired),
            (503, ErrorCode::ControlQuorumUnavailable),
        ] {
            let wording = describe(&refused(status, code.clone(), "5"));
            assert_eq!(wording, super::code(&code), "{code}");
        }
    }
}
