use super::*;

#[tokio::test]
async fn project_membership_scopes_administration_and_borrowing() {
    let f = Fixture::build().await;
    project_member(
        &f.s,
        session_actor(f.auth("organisation_owner")),
        f.empty_project,
        3,
        ProjectRole::Owner,
    )
    .await;
    seed_ephemeral_matrix(&f, "submitEphemeral").await;
    let server = f.serve().await;
    let person = f.auth("member");
    let member_project = f.project_path();
    let owner_project = format!(
        "/organisations/{}/projects/{}",
        f.org, f.empty_project.project_id
    );

    let member_path = |project: &str| format!("{project}/members/{}", id(1050));
    let grant = json!({"organisationMemberId": id(9), "role": "member"});
    server
        .send(
            Method::PUT,
            &member_path(&member_project),
            person,
            Some(grant.clone()),
            None,
        )
        .await
        .code(ErrorCode::Forbidden);
    let added = server
        .send(
            Method::PUT,
            &member_path(&owner_project),
            person,
            Some(grant),
            None,
        )
        .await;
    added.assert_status(201);
    assert_eq!(added.json()["role"], "member");

    let key_path = |project: &str| format!("{project}/keys/{}", id(1051));
    let token = credential(CredentialKind::ProjectKey);
    let key = json!({"name": "Builder", "token": token, "actions": ["permanent:write"]});
    server
        .send(
            Method::PUT,
            &key_path(&member_project),
            person,
            Some(key.clone()),
            None,
        )
        .await
        .code(ErrorCode::Forbidden);
    let created = server
        .send(
            Method::PUT,
            &key_path(&owner_project),
            person,
            Some(key),
            None,
        )
        .await;
    created.assert_status(201);
    assert_eq!(created.json()["actions"], json!(["permanent:write"]));

    let builder = Auth::key(&token);
    let service = |project: &str| format!("{project}/services/{}", id(1052));
    let spec = json!({"spec": permanent_spec(PermanentKind::Service)});
    server
        .send(
            Method::PUT,
            &service(&member_project),
            &builder,
            Some(spec.clone()),
            None,
        )
        .await
        .code(ErrorCode::NotFound);
    server
        .send(
            Method::PUT,
            &service(&owner_project),
            &builder,
            Some(spec),
            None,
        )
        .await
        .assert_status(201);

    // Both roles can request a sandbox. The same request ID names independent
    // requests in the two projects.
    let request = |project: &str| format!("{project}/ephemeral-requests/{}", id(1053));
    server
        .send(
            Method::PUT,
            &request(&owner_project),
            &builder,
            Some(relative_submission()),
            None,
        )
        .await
        .code(ErrorCode::NotFound);
    for (path, scope) in [
        (&member_project, f.project),
        (&owner_project, f.empty_project),
    ] {
        let path = request(path);
        let reply = server
            .send(
                Method::PUT,
                &path,
                person,
                Some(relative_submission()),
                None,
            )
            .await;
        reply.assert_status(201);
        let waiting = reply.json();
        assert_eq!(waiting["state"], "waiting");
        assert_eq!(waiting["project"], json!(scope));
        let cancelled = server
            .send(
                Method::PUT,
                &format!("{path}/cancel"),
                person,
                Some(json!({"generation": waiting["generation"]})),
                None,
            )
            .await;
        cancelled.assert_status(200);
        assert_eq!(cancelled.json()["state"], "cancelled");
    }
    server.stop().await;
}
