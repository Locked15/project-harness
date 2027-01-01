//! Actor-scoped interpretation of the existing branch-aware memory.
//! Trusted adapters write events. Dialogue consumers only receive projections.
use crate::{director::Ambient, memory::Memory};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Invalid(&'static str),
    Database(rusqlite::Error),
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(reason) => out.write_str(reason),
            Self::Database(_) => out.write_str("social memory unavailable"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub enum Version {
    #[serde(rename = "v1")]
    V1,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(deny_unknown_fields)]
pub struct EventRef {
    pub branch: String,
    pub key: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Sense {
    Sight,
    Sound,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Verification {
    Unverified,
    Confirmed,
    Refuted,
    /// Requires affirmative evidence of intent, beyond factual contradiction.
    Deception,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Review {
    pub statement: EventRef,
    pub verdict: Verification,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Content {
    /// A single perceivable cue. Report seeing a blow and hearing an
    /// argument as separate events with separate audiences.
    World {
        source: String,
        fact: String,
        sense: Sense,
        review: Option<Review>,
    },
    /// Hearing an invocation proves the words were spoken, not the mandate.
    Said {
        speaker: String,
        text: String,
        authority: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EventV1 {
    pub version: Version,
    pub branch: String,
    pub key: String,
    pub time_ms: u64,
    pub witnesses: Vec<String>,
    pub content: Content,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Perception {
    Direct { sense: Sense },
    Rumour { from: String, parent: i64 },
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ObservationV1 {
    pub version: Version,
    pub id: i64,
    pub observer: String,
    pub event: EventRef,
    pub time_ms: u64,
    pub perception: Perception,
    pub content: Content,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BeliefV1 {
    pub version: Version,
    pub observer: String,
    pub statement: EventRef,
    pub speaker: String,
    pub text: String,
    pub authority: Option<String>,
    pub source: Perception,
    /// Confidence in the statement's content, not in having heard it.
    pub confidence_pct: u8,
    pub verification: Verification,
    /// Ordered references into this observer's own timeline.
    pub grounds: Vec<i64>,
}

const PREFIX: &str = "\x1eharness.social:";

fn valid_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

impl EventRef {
    // Reserve a non-actor visibility key for lookup. Memory snapshots copy
    // these references atomically with the witnesses, including unwitnessed facts.
    fn index(&self) -> String {
        format!("{PREFIX}{}:{}{}", self.branch.len(), self.branch, self.key)
    }
}

pub struct Social<'a> {
    memory: &'a mut Memory,
    branch: String,
}

impl<'a> Social<'a> {
    /// The caller loads the checkpoint first. Branch labels scope new event
    /// keys; inherited knowledge comes exclusively from Memory's current slot.
    pub fn new(memory: &'a mut Memory, branch: impl Into<String>) -> Self {
        Self {
            memory,
            branch: branch.into(),
        }
    }

    fn lookup(&self, key: &EventRef) -> Result<Option<(i64, EventV1)>> {
        let Some(row) = self.memory.recall(&key.index(), 1)?.pop() else {
            return Ok(None);
        };
        Ok(Some((row.id, decode(&row.text)?)))
    }

    /// Idempotent per (branch, key). Never accept world events from dialogue text.
    pub fn record(&mut self, event: EventV1) -> Result<i64> {
        if event.branch != self.branch
            || !valid_id(&event.branch)
            || !valid_id(&event.key)
            || event.witnesses.iter().any(|id| !valid_id(id))
            || event.witnesses.iter().collect::<BTreeSet<_>>().len() != event.witnesses.len()
        {
            return Err(Error::Invalid("invalid event identity or witness"));
        }
        let key = EventRef {
            branch: event.branch.clone(),
            key: event.key.clone(),
        };
        if let Some((id, old)) = self.lookup(&key)? {
            return if event == old {
                Ok(id)
            } else {
                Err(Error::Invalid("event key reused"))
            };
        }
        let sight = match &event.content {
            Content::World {
                source,
                fact,
                sense,
                review,
            } => {
                if !valid_id(source) || fact.trim().is_empty() {
                    return Err(Error::Invalid("missing world evidence"));
                }
                if let Some(review) = review {
                    let Some((_, statement)) = self.lookup(&review.statement)? else {
                        return Err(Error::Invalid("unknown statement"));
                    };
                    if !matches!(statement.content, Content::Said { .. })
                        || statement.time_ms > event.time_ms
                    {
                        return Err(Error::Invalid("invalid review target"));
                    }
                }
                *sense == Sense::Sight
            }
            Content::Said {
                speaker,
                text,
                authority,
            } => {
                if !valid_id(speaker)
                    || text.trim().is_empty()
                    || authority.as_ref().is_some_and(|s| !valid_id(s))
                {
                    return Err(Error::Invalid("invalid statement"));
                }
                false
            }
        };
        let index = key.index();
        let mut recipients: Vec<_> = event.witnesses.iter().map(String::as_str).collect();
        if let Content::Said { speaker, .. } = &event.content {
            recipients.push(speaker);
        }
        recipients.push(&index);
        let body = serde_json::to_string(&event).map_err(|_| Error::Invalid("invalid event"))?;
        Ok(self
            .memory
            .observe(&recipients, sight, &format!("{PREFIX}{body}"))?)
    }

    /// Invoke only after the adapter confirms that the listener heard the retelling.
    pub fn retell(&mut self, from: &str, to: &str, observation: i64) -> Result<i64> {
        if !valid_id(to)
            || from == to
            || !self.observations(from)?.iter().any(|o| o.id == observation)
        {
            return Err(Error::Invalid(
                "invalid listener or inaccessible observation",
            ));
        }
        Ok(self.memory.retell(from, to, observation)?)
    }

    pub fn observations(&self, npc: &str) -> Result<Vec<ObservationV1>> {
        if !valid_id(npc) {
            return Err(Error::Invalid("invalid observer"));
        }
        let mut observations = Vec::new();
        for row in self.memory.recall(npc, u32::MAX)?.into_iter().rev() {
            if row.kind == "turn" || !row.text.starts_with(PREFIX) {
                continue;
            }
            let event = decode(&row.text)?;
            let perception = match row.kind.as_str() {
                "rumour" => Perception::Rumour {
                    from: row.source,
                    parent: row.cause.ok_or(Error::Invalid("missing rumour parent"))?,
                },
                "sight" => Perception::Direct {
                    sense: Sense::Sight,
                },
                "sound" => Perception::Direct {
                    sense: Sense::Sound,
                },
                _ => continue,
            };
            observations.push(ObservationV1 {
                version: Version::V1,
                id: row.id,
                observer: npc.to_owned(),
                event: EventRef {
                    branch: event.branch,
                    key: event.key,
                },
                time_ms: event.time_ms,
                perception,
                content: event.content,
            });
        }
        Ok(observations)
    }

    pub fn beliefs(&self, npc: &str) -> Result<Vec<BeliefV1>> {
        let mut beliefs = BTreeMap::new();
        let mut reviews = Vec::new();
        for row in self.observations(npc)? {
            match row.content {
                Content::Said {
                    speaker,
                    text,
                    authority,
                } => {
                    let direct = matches!(row.perception, Perception::Direct { .. });
                    let belief = beliefs
                        .entry(row.event.clone())
                        .or_insert_with(|| BeliefV1 {
                            version: Version::V1,
                            observer: npc.to_owned(),
                            statement: row.event,
                            speaker,
                            text,
                            authority,
                            source: row.perception.clone(),
                            confidence_pct: 25,
                            verification: Verification::Unverified,
                            grounds: vec![],
                        });
                    if direct {
                        belief.source = row.perception;
                        belief.confidence_pct = 50;
                    }
                    belief.grounds.push(row.id);
                }
                Content::World {
                    review: Some(check),
                    ..
                } if matches!(row.perception, Perception::Direct { .. }) => {
                    reviews.push((row.time_ms, row.id, check));
                }
                _ => {}
            }
        }
        reviews.sort_by_key(|(time, id, _)| (*time, *id));
        for (_, id, check) in reviews {
            if let Some(belief) = beliefs.get_mut(&check.statement) {
                belief.grounds.push(id);
                match check.verdict {
                    Verification::Unverified => continue,
                    Verification::Confirmed => belief.confidence_pct = 100,
                    Verification::Refuted | Verification::Deception => belief.confidence_pct = 0,
                }
                belief.verification = check.verdict;
            }
        }
        for belief in beliefs.values_mut() {
            belief.grounds.sort_unstable();
        }
        Ok(beliefs.into_values().collect())
    }

    /// Private reputation is recomputed from the latest supported verdict on
    /// each directly heard claim. Rechecking cannot multiply a penalty.
    pub fn trust(&self, npc: &str, subject: &str) -> Result<i16> {
        let mut score = 0i64;
        for belief in self.beliefs(npc)? {
            if belief.speaker == subject && matches!(belief.source, Perception::Direct { .. }) {
                score += match belief.verification {
                    Verification::Unverified => 0,
                    Verification::Confirmed => 5,
                    Verification::Refuted => -5,
                    Verification::Deception => -20,
                };
            }
        }
        Ok(score.clamp(-100, 100) as i16)
    }
}

fn decode(body: &str) -> Result<EventV1> {
    body.strip_prefix(PREFIX)
        .and_then(|s| serde_json::from_str(s).ok())
        .ok_or(Error::Invalid("unsupported social event"))
}

/// A fresh, adapter-confirmed perception snapshot for one direction of speech.
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SceneFrameV1 {
    pub version: Version,
    pub branch: String,
    pub epoch: u64,
    pub now_ms: u64,
    pub location: String,
    pub speaker: String,
    pub listener: String,
    pub audible: bool,
    pub player_busy: bool,
    pub in_combat: bool,
}

#[derive(Default)]
pub struct Scene {
    budget: Ambient,
    previous: Option<SceneFrameV1>,
    last_trigger: i64,
    next_start: u64,
}

impl Scene {
    pub fn interrupt(&mut self) {
        self.budget.player_start();
        self.previous = None;
    }

    /// Authorizes one line. This never grants knowledge on its own. Only an
    /// independently perceived event can trigger a new scene, never a rumour.
    pub fn allow_line(
        &mut self,
        social: &Social<'_>,
        frame: &SceneFrameV1,
        observation: i64,
    ) -> Result<Option<ObservationV1>> {
        let now = frame.now_ms;
        if frame.player_busy
            || frame.in_combat
            || !frame.audible
            || frame.branch != social.branch
            || frame.epoch != social.memory.epoch()
            || frame.listener == frame.speaker
            || !valid_id(&frame.location)
            || !valid_id(&frame.listener)
            || !valid_id(&frame.speaker)
        {
            self.interrupt();
            return Ok(None);
        }
        if now >= self.next_start {
            self.previous = None;
        }
        if let Some(first) = &self.previous {
            if first.branch != frame.branch
                || first.epoch != frame.epoch
                || first.location != frame.location
                || first.speaker != frame.listener
                || first.listener != frame.speaker
                || now <= first.now_ms
                || now >= first.now_ms.saturating_add(10_000)
            {
                self.interrupt();
                return Ok(None);
            }
        } else if now < self.next_start || observation <= self.last_trigger {
            return Ok(None);
        }
        let Some(row) = social
            .observations(&frame.speaker)?
            .into_iter()
            .find(|row| row.id == observation)
        else {
            return Ok(None);
        };
        if self.previous.is_none() {
            if matches!(row.perception, Perception::Rumour { .. }) {
                return Ok(None);
            }
            self.budget.player_stop();
            self.budget.begin();
            self.next_start = now.saturating_add(30_000);
            self.last_trigger = observation;
        }
        if !self.budget.take_line() {
            self.previous = None;
            return Ok(None);
        }
        self.previous = Some(frame.clone());
        Ok(Some(row))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim() -> EventV1 {
        EventV1 {
            version: Version::V1,
            branch: "A".into(),
            key: "mandate".into(),
            time_ms: 10,
            witnesses: vec!["merchant".into(), "witness".into()],
            content: Content::Said {
                speaker: "player".into(),
                text: "The captain sent me.".into(),
                authority: Some("captain".into()),
            },
        }
    }

    fn review(time_ms: u64, verdict: Verification) -> EventV1 {
        EventV1 {
            key: format!("inspection-{time_ms}"),
            time_ms,
            witnesses: vec!["merchant".into()],
            content: Content::World {
                source: "registry".into(),
                fact: "Examined the signed record".into(),
                sense: Sense::Sight,
                review: Some(Review {
                    statement: EventRef {
                        branch: "A".into(),
                        key: "mandate".into(),
                    },
                    verdict,
                }),
            },
            ..claim()
        }
    }

    #[test]
    fn versioned_events_reject_identity_and_schema_conflicts() -> Result<()> {
        let wire = serde_json::to_value(claim()).unwrap();
        assert_eq!(wire["version"], "v1");
        assert_eq!(
            serde_json::from_value::<EventV1>(wire.clone()).unwrap(),
            claim()
        );
        let mut bad = wire.clone();
        bad["version"] = "v2".into();
        assert!(serde_json::from_value::<EventV1>(bad).is_err());
        let mut bad = wire;
        bad["content"]["review"] = "confirmed".into();
        assert!(serde_json::from_value::<EventV1>(bad).is_err());

        let mut db = Memory::open(":memory:")?;
        let mut s = Social::new(&mut db, "A");
        assert!(s.record(review(30, Verification::Confirmed)).is_err());
        let id = s.record(claim())?;
        assert_eq!(id, s.record(claim())?);
        assert!(
            s.record(EventV1 {
                time_ms: 11,
                ..claim()
            })
            .is_err()
        );
        assert!(
            s.record(EventV1 {
                branch: "B".into(),
                ..claim()
            })
            .is_err()
        );
        assert!(s.record(review(9, Verification::Confirmed)).is_err());
        assert_eq!(s.observations("player")?.len(), 1);
        assert!(s.observations("captain")?.is_empty());
        Ok(())
    }

    #[test]
    fn evidence_is_private_and_revisable() -> Result<()> {
        let mut db = Memory::open(":memory:")?;
        let mut s = Social::new(&mut db, "A");
        let utterance = s.record(claim())?;
        let unknown = s.record(review(20, Verification::Unverified))?;
        let belief = s.beliefs("merchant")?.remove(0);
        assert_eq!(belief.authority.as_deref(), Some("captain"));
        assert_eq!(belief.grounds, [utterance, unknown]);
        assert_eq!(belief.verification, Verification::Unverified);
        assert_eq!(s.trust("merchant", "player")?, 0);
        s.record(review(30, Verification::Refuted))?;
        assert_eq!(
            s.beliefs("merchant")?[0].verification,
            Verification::Refuted
        );
        let contradiction = s.trust("merchant", "player")?;
        s.record(review(40, Verification::Deception))?;
        assert!(s.trust("merchant", "player")? < contradiction);
        assert_eq!(s.trust("witness", "player")?, 0);
        assert_eq!(s.beliefs("witness")?[0].grounds, [utterance]);
        s.record(review(60, Verification::Confirmed))?;
        s.record(review(50, Verification::Deception))?;
        assert!(s.trust("merchant", "player")? > 0);
        assert_eq!(s.beliefs("merchant")?[0].confidence_pct, 100);
        Ok(())
    }

    #[test]
    fn hearsay_and_save_boundaries_survive_reopen()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir_in(".")?;
        let path = dir.path().join("memory.db");
        let mut db = Memory::open(&path)?;
        let utterance = Social::new(&mut db, "A").record(claim())?;
        db.save("before")?;
        {
            let mut s = Social::new(&mut db, "B");
            let check = s.record(EventV1 {
                branch: "B".into(),
                ..review(30, Verification::Deception)
            })?;
            assert!(s.retell("absent", "guard", utterance).is_err());
            let first = s.retell("merchant", "absent", utterance)?;
            s.retell("absent", "guard", first)?;
            s.retell("merchant", "guard", check)?;
            let gossip = s.beliefs("guard")?.remove(0);
            assert_eq!(gossip.verification, Verification::Unverified);
            assert_eq!(
                gossip.source,
                Perception::Rumour {
                    from: "absent".into(),
                    parent: first
                }
            );
            assert!(gossip.confidence_pct < s.beliefs("witness")?[0].confidence_pct);
            assert!(
                !serde_json::to_string(&s.observations("guard")?)
                    .unwrap()
                    .contains("witness")
            );
        }
        db.save("after")?;
        drop(db);
        let mut db = Memory::open(path)?;
        db.restore("before")?;
        let fork = Social::new(&mut db, "C");
        assert!(fork.observations("guard")?.is_empty());
        assert_eq!(fork.trust("merchant", "player")?, 0);
        db.restore("after")?;
        assert!(Social::new(&mut db, "D").trust("merchant", "player")? < 0);
        db.load_checkpoint(None)?;
        assert!(Social::new(&mut db, "new").beliefs("merchant")?.is_empty());
        Ok(())
    }

    #[test]
    fn scene_respects_audibility_replay_window_and_player_priority() -> Result<()> {
        let mut db = Memory::open(":memory:")?;
        let mut s = Social::new(&mut db, "A");
        let id = s.record(claim())?;
        let mut scene = Scene::default();
        let mut frame = SceneFrameV1 {
            version: Version::V1,
            branch: "A".into(),
            epoch: 0,
            now_ms: 100,
            location: "inn".into(),
            speaker: "merchant".into(),
            listener: "absent".into(),
            audible: false,
            in_combat: false,
            player_busy: false,
        };
        assert!(scene.allow_line(&s, &frame, id)?.is_none());
        frame.audible = true;
        for invalid in [
            SceneFrameV1 {
                in_combat: true,
                ..frame.clone()
            },
            SceneFrameV1 {
                epoch: 1,
                ..frame.clone()
            },
            SceneFrameV1 {
                branch: "other".into(),
                ..frame.clone()
            },
        ] {
            assert!(scene.allow_line(&s, &invalid, id)?.is_none());
        }
        assert!(scene.allow_line(&s, &frame, id)?.is_some());
        assert!(s.observations("absent")?.is_empty());
        let heard = s.retell("merchant", "absent", id)?;
        for (elapsed, location) in [(10_000, "inn"), (1, "harbour")] {
            let mut other = Scene::default();
            assert!(other.allow_line(&s, &frame, id)?.is_some());
            let reply = SceneFrameV1 {
                speaker: frame.listener.clone(),
                listener: frame.speaker.clone(),
                now_ms: frame.now_ms + elapsed,
                location: location.into(),
                ..frame.clone()
            };
            assert!(other.allow_line(&s, &reply, heard)?.is_none());
        }
        std::mem::swap(&mut frame.speaker, &mut frame.listener);
        frame.now_ms += 1;
        assert!(scene.allow_line(&s, &frame, id)?.is_none());
        assert!(scene.allow_line(&s, &frame, heard)?.is_some());
        std::mem::swap(&mut frame.speaker, &mut frame.listener);
        frame.now_ms += 1;
        assert!(scene.allow_line(&s, &frame, id)?.is_none());
        frame.now_ms += 30_000;
        assert!(scene.allow_line(&s, &frame, id)?.is_none());
        let fresh = s.record(review(30, Verification::Confirmed))?;
        assert!(scene.allow_line(&s, &frame, fresh)?.is_some());
        frame.player_busy = true;
        frame.now_ms += 1;
        assert!(scene.allow_line(&s, &frame, heard)?.is_none());
        frame.player_busy = false;
        std::mem::swap(&mut frame.speaker, &mut frame.listener);
        assert!(scene.allow_line(&s, &frame, heard)?.is_none());
        frame.now_ms += 30_000;
        assert!(scene.allow_line(&s, &frame, heard)?.is_none());
        assert!(Scene::default().allow_line(&s, &frame, heard)?.is_none());
        Ok(())
    }
}
