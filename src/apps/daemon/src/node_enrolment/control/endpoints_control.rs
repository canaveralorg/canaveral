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
    matches!(
        request,
        placement::Request::ProjectEndpoints { .. } | placement::Request::ProjectEndpointsV2 { .. }
    )
}

pub(super) enum Format {
    V1,
    V2,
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
    format: Format,
) -> Result<placement::Reply, Failure> {
    if nonce.is_nil() {
        return Err(Failure::Api(ErrorCode::PermanentReportAuthority));
    }
    let roster = project_roster.ok_or_else(crypto_error)?;
    // The read runs as the authenticated host: the domain refuses a
    // consumer that is not one of its own executions.
    match format {
        Format::V1 => {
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
        Format::V2 => {
            let (snapshot, aliases) = store
                .read_project_endpoints_with_aliases(roster, subject.actor(), consumer)
                .await
                .map_err(|_| Failure::Api(ErrorCode::Unavailable))?
                .map_err(Failure::Api)?;
            Ok(placement::Reply::ProjectEndpointsV2 {
                nonce,
                controller,
                recipient: subject,
                snapshot,
                aliases,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::network::{
        ProjectEndpoint, ProjectEndpointSnapshot, ProjectNetworkSlice, MAX_PROJECT_ENDPOINTS,
    };

    fn fixture() -> (SubjectId, PermanentWork, ProjectEndpointSnapshot) {
        let subject = SubjectId {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            incarnation: 1,
        };
        let project = ProjectScope {
            organisation_id: Uuid::from_u128(4),
            project_id: Uuid::from_u128(5),
        };
        let consumer = PermanentWork {
            object: Object {
                collection: Collection::Permanent {
                    project,
                    resource_kind: PermanentKind::Service,
                },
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
        let snapshot = ProjectEndpointSnapshot {
            version: 1,
            project,
            revision: Cursor(1),
            clock: 10,
            slices: Vec::new(),
            endpoints: Vec::new(),
        };
        (subject, consumer, snapshot)
    }

    #[tokio::test]
    async fn a_nil_nonce_is_refused_before_the_store_is_read() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::create(
            directory.path().join("store.sqlite3"),
            canaveral_store::OpenOptions::default(),
        )
        .await
        .unwrap();
        let (subject, consumer, _) = fixture();
        // No roster at all: the nonce is checked first.
        for format in [Format::V1, Format::V2] {
            assert!(matches!(
                reply(
                    &store,
                    None,
                    subject.actor(),
                    subject,
                    Uuid::nil(),
                    consumer,
                    format,
                )
                .await,
                Err(Failure::Api(ErrorCode::PermanentReportAuthority))
            ));
        }
        store.shutdown().await.unwrap();
    }

    #[test]
    fn aliases_are_carried_only_by_the_separate_opt_in_exchange() {
        #[derive(Serialize, Deserialize)]
        #[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
        enum LegacyRequest {
            ProjectEndpoints {
                nonce: Uuid,
                consumer: PermanentWork,
            },
        }
        #[derive(Serialize, Deserialize)]
        #[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
        enum LegacyReply {
            ProjectEndpoints {
                nonce: Uuid,
                controller: NodeActor,
                recipient: SubjectId,
                snapshot: ProjectEndpointSnapshot,
            },
        }

        let (recipient, consumer, snapshot) = fixture();
        let controller = recipient.actor();
        let nonce = Uuid::from_u128(6);
        let v1_request = placement::Request::ProjectEndpoints { nonce, consumer };
        let v1_reply = placement::Reply::ProjectEndpoints {
            nonce,
            controller,
            recipient,
            snapshot: snapshot.clone(),
        };
        let legacy_request =
            serde_json::to_vec(&LegacyRequest::ProjectEndpoints { nonce, consumer }).unwrap();
        let legacy_reply = serde_json::to_vec(&LegacyReply::ProjectEndpoints {
            nonce,
            controller,
            recipient,
            snapshot: snapshot.clone(),
        })
        .unwrap();
        assert_eq!(serde_json::to_vec(&v1_request).unwrap(), legacy_request);
        assert_eq!(serde_json::to_vec(&v1_reply).unwrap(), legacy_reply);
        assert!(matches!(
            serde_json::from_slice::<placement::Request>(&legacy_request).unwrap(),
            placement::Request::ProjectEndpoints { .. }
        ));
        assert!(matches!(
            serde_json::from_slice::<placement::Reply>(&legacy_reply).unwrap(),
            placement::Reply::ProjectEndpoints { .. }
        ));

        let v2_request = placement::Request::ProjectEndpointsV2 { nonce, consumer };
        for request in [&v1_request, &v2_request] {
            assert!(is_project_read(request));
            assert_eq!(
                reply_limit(request),
                placement::PROJECT_ENDPOINT_REPLY_BYTES
            );
        }
        let encoded_request = serde_json::to_vec(&v2_request).unwrap();
        assert!(serde_json::from_slice::<LegacyRequest>(&encoded_request).is_err());
        assert!(
            matches!(serde_json::from_slice::<placement::Request>(&encoded_request).unwrap(),
            placement::Request::ProjectEndpointsV2 { nonce: decoded, consumer: work }
                if decoded == nonce && work == consumer)
        );
        let aliases = BTreeMap::from([("web".into(), consumer.object.id)]);
        let encoded_reply = serde_json::to_vec(&placement::Reply::ProjectEndpointsV2 {
            nonce,
            controller,
            recipient,
            snapshot: snapshot.clone(),
            aliases: aliases.clone(),
        })
        .unwrap();
        assert!(serde_json::from_slice::<LegacyReply>(&encoded_reply).is_err());
        assert!(
            matches!(serde_json::from_slice::<placement::Reply>(&encoded_reply).unwrap(),
            placement::Reply::ProjectEndpointsV2 { snapshot: decoded, aliases: names, .. }
                if decoded == snapshot && names == aliases)
        );
    }

    #[test]
    fn a_full_alias_reply_fits_the_existing_project_frame_limit() {
        let (recipient, _, mut snapshot) = fixture();
        snapshot.slices = vec![
            ProjectNetworkSlice {
                node: NodeActor {
                    incarnation: u64::MAX,
                    ..recipient.actor()
                },
                generation: u64::MAX,
                base: "10.143.255.192".parse().unwrap(),
                prefix: 26,
                empty: false,
                routed: true,
            };
            64
        ];
        let mut aliases = BTreeMap::new();
        for index in 0..MAX_PROJECT_ENDPOINTS {
            let service_id = Uuid::from_u128(index as u128 + 1);
            aliases.insert(format!("a{index:062}"), service_id);
            snapshot.endpoints.push(ProjectEndpoint {
                service_id,
                replica: 31,
                permit: u64::MAX,
                address: "10.143.255.254".parse().unwrap(),
                valid_until: u64::MAX,
            });
        }
        let wire = Reply::PlacementV1 {
            reply: placement::Reply::ProjectEndpointsV2 {
                nonce: Uuid::from_u128(6),
                controller: recipient.actor(),
                recipient,
                snapshot,
                aliases,
            },
        };
        assert!(
            serde_json::to_vec(&wire).unwrap().len() <= placement::PROJECT_ENDPOINT_REPLY_BYTES
        );
    }
}
