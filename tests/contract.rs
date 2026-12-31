//! External consumer of only the public crate. No game installation or network.
use harness_core::{
    contract::{Contract, Incompatible, Requirements, current},
    memory::Memory,
    providers::{DialogueAdapter, Error, Profile, Provider},
};

const REQUIRED: Requirements<'static> = Requirements {
    major: 1,
    min_minor: 0,
    required: &["dialogue.adapter", "memory.checkpoints", "models.mock"],
};

#[test]
fn additive_features_and_future_minor_are_safe() {
    let mut core = current();
    assert_eq!(
        core.features.contains("audio.capture"),
        cfg!(feature = "microphone")
    );
    core.check(REQUIRED).unwrap();
    core.minor += 1;
    core.features.insert("future.experimental".into());
    let mut manifest = serde_json::to_value(core).unwrap();
    manifest["optional_metadata"] = serde_json::json!({"next":true});
    let mut available: Contract = serde_json::from_value(manifest).unwrap();
    available.check(REQUIRED).unwrap();
    assert_eq!(
        available.check(Requirements {
            min_minor: available.minor + 1,
            ..REQUIRED
        }),
        Err(Incompatible::Minor)
    );
    available.features.remove("memory.checkpoints");
    assert_eq!(
        available.check(REQUIRED),
        Err(Incompatible::Missing("memory.checkpoints"))
    );
    available.major += 1;
    assert_eq!(available.check(REQUIRED), Err(Incompatible::Major));
}

struct Fixture;
#[test]
fn approach_checks_are_additive_for_an_independent_connector() {
    use harness_core::services::checks::{Outcome, resolve};
    use std::time::Duration;
    let needs = Requirements {
        major: 1,
        min_minor: 1,
        required: &["checks.approach"],
    };
    let mut api = current();
    api.check(needs).unwrap();
    api.features.remove("checks.approach");
    assert_eq!(
        api.check(needs),
        Err(Incompatible::Missing("checks.approach"))
    );
    api.check(REQUIRED).unwrap();
    let provider = Provider::<Fixture>::new(
        Profile::parse(include_str!("../profiles/offline.toml")).unwrap(),
        false,
    )
    .unwrap();
    let timeout = Duration::from_secs(1);
    assert_eq!(provider.score_argument("example", timeout), Ok(0));
    let grade = provider
        .score_approach("request", "example", "visible", timeout)
        .unwrap();
    assert_eq!(grade, 0);
    assert_eq!(
        resolve(56, grade, &[0, 1, 2, 3, 4, 5], 56),
        Some(Outcome {
            chance: 56,
            modifier: 0,
            success: true
        })
    );
}
impl DialogueAdapter for Fixture {
    const DEFAULT_LANGUAGE: &'static str = "en";
    fn character_prompt(name: &str, _: &str) -> Result<String, Error> {
        Ok(format!("test persona {name}"))
    }
    fn mock_target<'a>(_: &str, candidates: &'a [(String, String, f64)]) -> Option<&'a str> {
        candidates.first().map(|x| x.0.as_str())
    }
    fn mock_answer(_: &str, returning: bool, _: &str) -> String {
        if returning { "continued" } else { "first" }.into()
    }
    fn mock_transcript(_: Option<&str>) -> &'static str {
        "fixture"
    }
}

#[test]
fn independent_connector_can_restore_only_its_observers_context() {
    current().check(REQUIRED).unwrap();
    let mut memory = Memory::open(":memory:").unwrap();
    let mut provider = Provider::<Fixture>::new(
        Profile::parse(include_str!("../profiles/offline.toml")).unwrap(),
        false,
    )
    .unwrap();
    let actor = "actor-1";
    let query = "question";
    let first = provider.reply(actor, "A", query, None, "en").unwrap();
    assert_eq!(first, "first");
    memory.save("empty").unwrap();
    memory.remember_turn(actor, query, &first).unwrap();
    memory.save("after").unwrap();
    for (slot, expected) in [("empty", "first"), ("after", "continued")] {
        memory.restore(slot).unwrap();
        assert!(memory.recent_turns("actor-2").unwrap().is_empty());
        let turns = memory.recent_turns(actor).unwrap();
        let history: Vec<_> = turns
            .iter()
            .map(|(q, a)| (q.as_str(), a.as_str()))
            .collect();
        assert_eq!(
            provider
                .reply_with_history(actor, "A", "follow-up", &history, "en")
                .unwrap(),
            expected
        );
    }
}
