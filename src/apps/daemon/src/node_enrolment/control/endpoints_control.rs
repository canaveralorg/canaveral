//! Network's node-protocol reads at control: the project endpoint snapshot a
//! host reads for one of its own executions. The dispatcher in `control`
//! authenticates the host and reads the committed roster; this module
//! answers the read and names the two places the read differs from other
//! placement requests.

use super::*;

/// The reply limit of a placement request: a project endpoint snapshot may
/// be larger than any other placement reply.
pub(super) fn reply_limit(request: &placement::Request) -> usize {
    if is_project_read(request) {
        placement::PROJECT_ENDPOINT_REPLY_BYTES
    } else {
        placement::REPLY_BYTES
    }
}

/// Whether `request` is a project endpoint read, which is admitted only on
/// the committed control roster and answered from the applied snapshot.
pub(super) fn is_project_read(request: &placement::Request) -> bool {
    matches!(request, placement::Request::ProjectEndpoints { .. })
}

/// Answer a project endpoint read for the authenticated host `subject`. A
/// nil nonce is refused before any store read.
pub(super) async fn reply(
    store: &SqliteStore,
    project_roster: Option<canaveral_store::replication::Revision>,
    controller: NodeActor,
    subject: SubjectId,
    nonce: Uuid,
    consumer: PermanentWork,
) -> Result<placement::Reply, Failure> {
    if nonce.is_nil() {
        return Err(Failure::Api(ErrorCode::PermanentReportAuthority));
    }
    let roster = project_roster.ok_or_else(crypto_error)?;
    // The read runs as the authenticated host: the domain refuses a
    // consumer that is not one of its own executions.
    let snapshot = store
        .read_project_endpoints(roster, subject.actor(), consumer)
        .await
        .map_err(|_| Failure::Api(ErrorCode::Unavailable))?
        .map_err(Failure::Api)?;
    Ok(placement::Reply::ProjectEndpoints {
        nonce,
        controller,
        recipient: subject,
        snapshot,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_nil_nonce_is_refused_before_the_store_is_read() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::create(
            directory.path().join("store.sqlite3"),
            canaveral_store::OpenOptions::default(),
        )
        .await
        .unwrap();
        let subject = SubjectId {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            incarnation: 1,
        };
        let consumer = PermanentWork {
            object: Object {
                collection: Collection::Nodes,
                id: Uuid::from_u128(3),
            },
            replica: 0,
            permit: ReportPermit {
                id: 1,
                reservation_revision: Some(1),
                protection: PermanentProtection::Local,
                node: subject.actor(),
                generation: 1,
            },
        };
        // No roster at all: the nonce is checked first.
        assert!(matches!(
            reply(
                &store,
                None,
                subject.actor(),
                subject,
                Uuid::nil(),
                consumer
            )
            .await,
            Err(Failure::Api(ErrorCode::PermanentReportAuthority))
        ));
        assert!(is_project_read(&placement::Request::ProjectEndpoints {
            nonce: Uuid::nil(),
            consumer,
        }));
        assert_eq!(
            reply_limit(&placement::Request::ProjectEndpoints {
                nonce: Uuid::nil(),
                consumer,
            }),
            placement::PROJECT_ENDPOINT_REPLY_BYTES
        );
        store.shutdown().await.unwrap();
    }
}
