//! The profiles on the Connection screen, with a fake installation and an
//! opt-in test against two local daemons.

mod common;
#[cfg(feature = "daemon-integration")]
#[path = "profiles/installed.rs"]
mod installed;

use std::{fs, time::Duration};

use canaveral_console::{
    api::Session,
    model::{
        errors,
        session::{self as model, ProfileRow, SignedOut},
        text,
    },
    shell::Shell,
};
use canaveral_sdk::{
    stored::{ProfileName, StoreError},
    testing::FakeResponse,
    ConfigError,
};
use common::{click, open, operations, profiles, retype, settle, spoken, state, Fixture};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::Value;

async fn opened(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    let opened = open(cx, fixture.connection()).await;
    settle(cx);
    opened
}

fn current(cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| Session::global(cx).read(cx).profile().map(str::to_owned))
}

fn index_of(cx: &mut TestAppContext, name: &str) -> usize {
    profiles(cx)
        .iter()
        .position(|row| row.name == name)
        .unwrap_or_else(|| panic!("{name} is not listed"))
}

#[gpui_kit::test]
async fn the_profiles_are_listed_with_their_sessions(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let local = fixture.save_profile("default", "http://localhost");
    let work = fixture.save_profile("work", "http://127.0.0.1:9");
    fixture.sign_in_profile("work", &work);
    let (window, _) = opened(cx, &fixture).await;

    let expected = [
        ProfileRow {
            name: "default".into(),
            address: local.to_string(),
            signed_in: false,
            current: true,
        },
        ProfileRow {
            name: "work".into(),
            address: work.to_string(),
            signed_in: true,
            current: false,
        },
    ];
    assert_eq!(profiles(cx), expected);
    let tree = spoken(cx, window);
    for row in &expected {
        assert!(tree.contains(&text::profile_row(row)), "{tree}");
    }
    // Only another profile can be chosen; each can be removed.
    assert!(tree.contains(&text::use_profile("work")));
    assert!(!tree.contains(&text::use_profile("default")));
    assert!(tree.contains(&text::remove_profile("default")));
}

#[gpui_kit::test]
async fn choosing_a_profile_switches_to_it_and_its_session(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let work = fixture.save_profile("work", "http://127.0.0.1:9");
    fixture.sign_in_profile("work", &work);
    let (window, _) = opened(cx, &fixture).await;
    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
    assert!(fixture.api.requests().is_empty());

    fixture.answer_me();
    let index = index_of(cx, "work");
    click(cx, window, ("use", index));
    assert!(
        matches!(state(cx), model::Session::SignedIn(_)),
        "{:?}",
        state(cx)
    );
    assert_eq!(current(cx).as_deref(), Some("work"));
    let address = cx.update(|cx| Session::global(cx).read(cx).address().to_owned());
    assert_eq!(address, work.to_string());
    // No screen that reads was visited, so only the account is read.
    assert_eq!(operations(&fixture), ["getMe"]);
    let rows = profiles(cx);
    assert!(rows.iter().any(|row| row.name == "work" && row.current));

    // The choice lasts: the poll keeps to it.
    cx.executor().advance_clock(Duration::from_secs(1));
    settle(cx);
    assert_eq!(current(cx).as_deref(), Some("work"));
}

#[gpui_kit::test]
async fn adding_a_profile_checks_it_saves_it_and_switches_to_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = opened(cx, &fixture).await;
    click(cx, window, "add-profile");
    let [name, address, ca] = cx.update(|cx| shell.read(cx).connection().read(cx).profile_fields());
    let not_a_certificate = fixture.folder().join("not-a-certificate.pem");
    fs::write(
        &not_a_certificate,
        "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let missing = fixture.folder().join("missing.pem");
    let cases = [
        (
            "Not A Name",
            "http://127.0.0.1:9",
            "",
            errors::store(StoreError::InvalidProfileName).unwrap(),
        ),
        (
            "lab",
            "ftp://127.0.0.1",
            "",
            errors::config(ConfigError::InvalidOrigin),
        ),
        (
            "lab",
            "http://203.0.113.5",
            "",
            errors::config(ConfigError::InvalidOrigin),
        ),
        (
            "lab",
            "https://canaveral.example",
            "",
            errors::PROFILE_CA_REQUIRED,
        ),
        (
            "lab",
            "https://canaveral.example",
            missing.to_str().unwrap(),
            errors::PROFILE_CA_UNREADABLE,
        ),
        (
            "lab",
            "https://canaveral.example",
            not_a_certificate.to_str().unwrap(),
            errors::PROFILE_CA_INVALID,
        ),
    ];
    for (typed_name, typed_address, typed_ca, expected) in cases {
        retype(cx, window, &name, typed_name);
        retype(cx, window, &address, typed_address);
        retype(cx, window, &ca, typed_ca);
        click(cx, window, "save-profile");
        let attempt = cx.update(|cx| Session::global(cx).read(cx).attempt().clone());
        assert_eq!(
            attempt,
            model::Attempt::Failed(expected.clone()),
            "{typed_name} {typed_address} {typed_ca}"
        );
        assert!(spoken(cx, window).contains(expected.what.as_ref()));
        assert_eq!(fixture.profiles.list().unwrap(), Vec::new());
    }

    retype(cx, window, &address, "http://127.0.0.1:9");
    retype(cx, window, &ca, "");
    click(cx, window, "save-profile");
    let saved = fixture
        .profiles
        .get(&ProfileName::new("lab").unwrap())
        .unwrap()
        .expect("profile.json is written");
    assert_eq!(saved.origin.to_string(), "http://127.0.0.1:9");
    assert_eq!((saved.account, saved.ca_certificate), (None, None));
    // The Console uses it now, and offers to sign in to it.
    assert_eq!(current(cx).as_deref(), Some("lab"));
    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
    let tree = spoken(cx, window);
    assert!(tree.contains(text::SIGN_IN_SECTION), "{tree}");
    assert!(
        !tree.contains(text::SAVE_PROFILE),
        "the form closed: {tree}"
    );
    assert!(fixture.api.requests().is_empty());

    // A second profile of that name is refused.
    click(cx, window, "add-profile");
    retype(cx, window, &name, "lab");
    click(cx, window, "save-profile");
    let attempt = cx.update(|cx| Session::global(cx).read(cx).attempt().clone());
    assert_eq!(attempt, model::Attempt::Failed(errors::PROFILE_EXISTS));
}

#[gpui_kit::test]
async fn removing_a_signed_in_profile_signs_it_out_first(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let work = fixture.save_profile("work", "http://127.0.0.1:9");
    fixture.sign_in_profile("work", &work);
    let (window, _) = opened(cx, &fixture).await;
    let index = index_of(cx, "work");
    click(cx, window, ("remove", index));
    // Nothing happens before the person confirms.
    assert!(spoken(cx, window).contains("Remove the profile work?"));
    assert!(fixture.api.requests().is_empty());

    fixture
        .api
        .reply("signOut", FakeResponse::new(204, Value::Null));
    click(cx, window, "confirm-remove");
    assert_eq!(operations(&fixture), ["signOut"]);
    assert_eq!(
        fixture.profiles.get(&ProfileName::new("work").unwrap()),
        Ok(None)
    );
    assert!(profiles(cx).iter().all(|row| row.name != "work"));
    assert_eq!(current(cx).as_deref(), Some("default"));
}

#[gpui_kit::test]
async fn a_refused_sign_out_keeps_the_profile(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let work = fixture.save_profile("work", "http://127.0.0.1:9");
    fixture.sign_in_profile("work", &work);
    let (window, _) = opened(cx, &fixture).await;
    fixture
        .api
        .reply("signOut", FakeResponse::problem(403, "forbidden"));
    let index = index_of(cx, "work");
    click(cx, window, ("remove", index));
    click(cx, window, "confirm-remove");
    assert!(fixture
        .profiles
        .get(&ProfileName::new("work").unwrap())
        .unwrap()
        .is_some());
    assert!(profiles(cx).iter().any(|row| row.name == "work"));
}

#[gpui_kit::test]
async fn removing_the_profile_in_use_switches_to_default(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let work = fixture.save_profile("work", "http://127.0.0.1:9");
    fixture.sign_in_profile("work", &work);
    let (window, _) = opened(cx, &fixture).await;
    fixture.answer_me();
    let index = index_of(cx, "work");
    click(cx, window, ("use", index));
    assert!(matches!(state(cx), model::Session::SignedIn(_)));

    fixture
        .api
        .reply("signOut", FakeResponse::new(204, Value::Null));
    let index = index_of(cx, "work");
    click(cx, window, ("remove", index));
    click(cx, window, "confirm-remove");
    assert_eq!(operations(&fixture), ["getMe", "signOut"]);
    assert_eq!(current(cx).as_deref(), Some("default"));
    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
}

#[gpui_kit::test]
async fn the_profile_in_use_is_not_removed_while_a_request_is_out(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.save_profile("default", "http://localhost");
    fixture.api.hang("getMe");
    open(cx, fixture.connection()).await;
    // Connecting starts before the SDK has loaded the current profile.
    // Wait for the request to leave, since its reply will never arrive.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while operations(&fixture).is_empty() {
        cx.run_until_parked();
        assert!(std::time::Instant::now() < deadline, "getMe never started");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(operations(&fixture), ["getMe"]);
    assert_eq!(current(cx).as_deref(), Some("default"));
    assert_eq!(state(cx), model::Session::Connecting);
    let session = cx.update(|cx| Session::global(cx));
    session.update(cx, |session, cx| session.remove_profile("default", cx));
    cx.run_until_parked();
    let attempt = cx.update(|cx| session.read(cx).attempt().clone());
    assert_eq!(attempt, model::Attempt::Failed(errors::PROFILE_BUSY));
    assert!(fixture
        .profiles
        .get(&ProfileName::default_profile())
        .unwrap()
        .is_some());
}

#[gpui_kit::test]
async fn a_profile_added_by_another_program_appears_after_the_poll(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    opened(cx, &fixture).await;
    assert_eq!(profiles(cx), Vec::new());
    // `canaveral login --profile work` in a terminal.
    fixture.save_profile("work", "http://127.0.0.1:9");
    cx.executor().advance_clock(Duration::from_secs(1));
    settle(cx);
    assert_eq!(
        profiles(cx)
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["work"]
    );
}
