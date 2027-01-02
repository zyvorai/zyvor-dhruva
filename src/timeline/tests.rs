// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use super::*;

/// 2026-01-01T00:00:00Z
const T: u64 = 1_767_225_600;

fn deploy(commit: &str, started: Option<u64>, finished: Option<u64>) -> Summary {
    Summary {
        commit: commit.repeat(40),
        status: "succeeded".into(),
        error: None,
        rendered: None,
        started,
        finished,
        approved_by: None,
    }
}

fn state() -> State {
    let object = |api: &str, kind: &str, name: &str| json!({"apiVersion": api, "kind": kind, "metadata": {"name": name, "namespace": "shop"}});
    let mut secret = object("v1", "Secret", "db");
    secret["stringData"] = json!({"password": "hunter2hunter2"});
    State {
        last: vec![
            object("apps/v1", "Deployment", "web"),
            object("kubevirt.io/v1", "VirtualMachine", "vm"),
            secret,
        ],
        history: vec![
            deploy("a", Some(T), Some(T + 60)),
            deploy("b", Some(T + 1000), Some(T + 1060)),
        ],
        record: None,
    }
}

fn raw(kind: &str, name: &str, at: u64, message: &str) -> Value {
    json!({"type": "Warning", "reason": "BackOff", "message": message, "count": 3,
        "involvedObject": {"kind": kind, "name": name, "namespace": "shop"},
        "firstTimestamp": rfc3339(at), "lastTimestamp": rfc3339(at + 30)})
}

fn one(event: Value) -> Event {
    let timeline = build("shop", &state(), &[event], Options::default());
    timeline.events.into_iter().next().unwrap()
}

#[test]
fn times_are_read_and_written() {
    assert_eq!(seconds("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(seconds("2026-01-01T00:00:00.123456Z"), Some(T));
    assert_eq!(seconds("2026-01-01T05:30:00+05:30"), Some(T));
    for time in [0, T, T + 86_399, seconds("2028-02-29T12:00:00Z").unwrap()] {
        assert_eq!(seconds(&rfc3339(time)), Some(time));
    }
    for bad in [
        "",
        "yesterday",
        "2026-13-01T00:00:00Z",
        "2026-01-01T00:00:00",
    ] {
        assert_eq!(seconds(bad), None, "{bad}");
    }
}

#[test]
fn correlates_by_when_an_event_began() {
    let at = |time| one(raw("Deployment", "web", time, "m")).correlation;
    assert_eq!(at(T - 1), None);
    assert_eq!(at(T + 10).unwrap().after, None);
    let after = at(T + 100).unwrap();
    assert_eq!((after.after, after.commit), (Some(40), "a".repeat(40)));
    // The later deployment wins, and the earlier one is counted only if near.
    let later = at(T + 1100).unwrap();
    assert_eq!((later.commit, later.others), ("b".repeat(40), 0));
    assert_eq!(at(T + 1010).unwrap().others, 0);
    assert_eq!(at(T + 1060 + 901), None);

    let close = [
        deploy("a", Some(T), Some(T + 60)),
        deploy("b", Some(T + 100), None),
    ];
    let found = correlate(T + 110, &close, 900).unwrap();
    assert_eq!((found.after, found.others), (None, 1));
    // One that never finished does not explain events for ever.
    assert_eq!(correlate(T + 5000, &close, 900), None);
    // No start: nothing was changed, or the history is old.
    let untimed = [deploy("c", None, Some(T)), deploy("d", None, None)];
    assert_eq!(correlate(T + 1, &untimed, 900), None);
}

#[test]
fn relates_tracked_objects_and_names_made_from_them() {
    let related = |kind, name| {
        build(
            "shop",
            &state(),
            &[raw(kind, name, T, "m")],
            Options::default(),
        )
        .events
        .pop()
        .map(|e| e.relation)
    };
    assert_eq!(related("Deployment", "web"), Some(Relation::Tracked));
    for (kind, name) in [
        ("Pod", "web-7d9f8b6c5-x2x4z"),
        ("ReplicaSet", "web-7d9f8b6c5"),
        ("Pod", "virt-launcher-vm-abcde"),
        ("VirtualMachineInstance", "vm"),
    ] {
        assert!(
            matches!(related(kind, name), Some(Relation::NameOf(_))),
            "{name}"
        );
    }
    for (kind, name) in [
        ("Pod", "web-api-7d9f8b6c5-x2x4z"),
        ("Pod", "webhook"),
        ("Service", "web"),
    ] {
        assert_eq!(related(kind, name), None, "{name}");
    }
}

#[test]
fn event_text_is_redacted_and_made_harmless() {
    let message = "password hunter2hunter2 or aHVudGVyMmh1bnRlcjI=\n\u{1b}[31mred\u{202e}";
    let event = one(raw("Deployment", "web", T, message));
    assert_eq!(event.message, "password [redacted] or [redacted]  [31mred ");
    let secret = one(raw("Secret", "db", T, "something odd"));
    assert!(secret.message.contains("withheld"));
    let long = one(raw("Deployment", "web", T, &"x".repeat(5000)));
    assert_eq!(long.message.len(), LONGEST_MESSAGE + 3);
}

#[test]
fn says_correlation_is_not_cause_in_both_outputs() {
    let mut normal = raw("Deployment", "web", T + 5, "scaled");
    normal["type"] = json!("Normal");
    let events = [raw("Deployment", "web", T + 100, "boom"), normal];
    let timeline = build("shop", &state(), &events, Options::default());
    assert_eq!(timeline.events.len(), 1);
    let text = timeline.to_text();
    assert!(text.contains(CAUTION));
    assert!(text.contains("began 40s after aaaaaaaaaaaa was deployed (correlation, not cause)"));
    let deployed = text.find("deploy  aaaa").unwrap();
    assert!(deployed < text.find("boom").unwrap());
    assert!(text.find("boom").unwrap() < text.find("deploy  bbbb").unwrap());
    let json = timeline.to_json();
    assert_eq!(json["caution"], CAUTION);
    assert_eq!(
        json["events"][0]["correlation"]["basis"],
        "time only, not cause"
    );

    let all = Options {
        all: true,
        ..Options::default()
    };
    assert_eq!(build("shop", &state(), &events, all).events.len(), 2);
}

struct Refused;

impl EventSource for Refused {
    async fn events(&self, _: &str) -> Result<Listing, ClusterError> {
        Err(ClusterError("forbidden".into()))
    }
}

#[tokio::test]
async fn an_unreadable_namespace_is_reported_as_a_gap() {
    let found = timeline(&Refused, "shop", &state(), Options::default()).await;
    assert_eq!(found.deployments.len(), 2);
    assert!(found.gaps[0].contains("shop"));
    assert!(found.to_text().contains("incomplete: namespace shop"));
}
