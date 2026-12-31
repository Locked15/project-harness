//! One SQLite database per world. Actor keys must identify instances, not templates.
use rusqlite::{Connection, OptionalExtension, Result, params};
use std::path::Path;

pub(crate) const VOICE_HISTORY: usize = 6;

pub struct Memory {
    db: Connection,
    epoch: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Observation {
    pub id: i64,
    pub kind: String,
    pub source: String,
    pub text: String,
    pub cause: Option<i64>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Summary {
    pub kind: String,
    pub source: String,
    pub count: i64,
    pub latest_id: i64,
}

impl Memory {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let db = Connection::open(path)?;
        db.pragma_update(None, "foreign_keys", true)?;
        match db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))? {
            0 => db.execute_batch(
                "BEGIN;
                 CREATE TABLE events(
                     id INTEGER PRIMARY KEY,
                     kind TEXT NOT NULL CHECK(kind IN ('sight','sound','rumour','turn')),
                     source TEXT NOT NULL, body TEXT NOT NULL,
                     reply TEXT, cause INTEGER REFERENCES events
                 );
                 CREATE TABLE slots(name TEXT PRIMARY KEY NOT NULL);
                 INSERT INTO slots VALUES ('');
                 CREATE TABLE visibility(
                     slot TEXT NOT NULL REFERENCES slots ON DELETE CASCADE,
                     actor TEXT NOT NULL, event INTEGER NOT NULL REFERENCES events,
                     PRIMARY KEY(slot, actor, event)
                 );
                 CREATE VIEW current_memory AS
                     SELECT v.actor, e.* FROM visibility v JOIN events e ON e.id=v.event
                     WHERE v.slot='';
                 PRAGMA user_version=1;
                 COMMIT;",
            )?,
            1 => {}
            _ => return Err(rusqlite::Error::InvalidQuery),
        }
        Ok(Self { db, epoch: 0 })
    }

    /// The caller supplies only confirmed observers of this particular sensory cue.
    pub fn observe(&mut self, witnesses: &[&str], visible: bool, text: &str) -> Result<i64> {
        let kind = if visible { "sight" } else { "sound" };
        self.record(witnesses, kind, "engine", text, None, None)
    }

    /// Attribute even an exact retelling to the speaker, never to the engine.
    pub fn retell(&mut self, from: &str, to: &str, event: i64) -> Result<i64> {
        let text: String = self.db.query_row(
            "SELECT body FROM current_memory WHERE actor=? AND id=?",
            params![from, event],
            |r| r.get(0),
        )?;
        self.record(&[to], "rumour", from, &text, None, Some(event))
    }

    pub fn remember_turn(&mut self, npc: &str, question: &str, reply: &str) -> Result<()> {
        self.record(&[npc], "turn", "player", question, Some(reply), None)?;
        Ok(())
    }

    fn record(
        &mut self,
        actors: &[&str],
        kind: &str,
        source: &str,
        body: &str,
        reply: Option<&str>,
        cause: Option<i64>,
    ) -> Result<i64> {
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO events(kind,source,body,reply,cause) VALUES (?,?,?,?,?)",
            params![kind, source, body, reply, cause],
        )?;
        let id = tx.last_insert_rowid();
        for actor in actors {
            tx.execute(
                "INSERT OR IGNORE INTO visibility VALUES ('',?,?)",
                params![actor, id],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    /// Only confirmed exchanges in this actor's current save branch, oldest first.
    pub fn recent_turns(&self, npc: &str) -> Result<Vec<(String, String)>> {
        let mut stmt = self.db.prepare(
            "SELECT body, reply FROM current_memory WHERE actor=? AND kind='turn' ORDER BY id DESC LIMIT ?",
        )?;
        let mut turns = stmt
            .query_map(params![npc, VOICE_HISTORY as i64], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<Result<Vec<_>>>()?;
        turns.reverse();
        Ok(turns)
    }

    pub fn last_turn(&self, npc: &str) -> Result<Option<(String, String)>> {
        self.db.query_row(
            "SELECT body, reply FROM current_memory WHERE actor=? AND kind='turn' ORDER BY id DESC LIMIT 1",
            [npc], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()
    }

    pub fn recall(&self, npc: &str, limit: u32) -> Result<Vec<Observation>> {
        let mut stmt = self.db.prepare(
            "SELECT id,kind,source,body,cause FROM current_memory WHERE actor=? ORDER BY id DESC LIMIT ?",
        )?;
        stmt.query_map(params![npc, limit], |row| {
            Ok(Observation {
                id: row.get(0)?,
                kind: row.get(1)?,
                source: row.get(2)?,
                text: row.get(3)?,
                cause: row.get(4)?,
            })
        })?
        .collect()
    }

    /// Fold older observations by provenance, keeping the ten latest entries verbatim.
    /// Always rebuild from visible events so repeated compaction cannot widen access.
    pub fn summary(&self, npc: &str) -> Result<Vec<Summary>> {
        let mut stmt = self.db.prepare(
            "WITH ranked AS (
                 SELECT id,kind,source,row_number() OVER (ORDER BY id DESC) AS pos,
                        count(*) OVER () AS total FROM current_memory WHERE actor=?
             ) SELECT kind,source,count(*),max(id) FROM ranked WHERE total>30 AND pos>10
               GROUP BY kind,source ORDER BY max(id)",
        )?;
        stmt.query_map([npc], |row| {
            Ok(Summary {
                kind: row.get(0)?,
                source: row.get(1)?,
                count: row.get(2)?,
                latest_id: row.get(3)?,
            })
        })?
        .collect()
    }

    /// Named slots contain immutable event references. The empty slot is the live branch.
    pub fn save(&mut self, slot: &str) -> Result<()> {
        if slot.is_empty() {
            return Err(rusqlite::Error::InvalidParameterName("empty slot".into()));
        }
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM slots WHERE name=?", [slot])?;
        tx.execute("INSERT INTO slots VALUES (?)", [slot])?;
        tx.execute(
            "INSERT INTO visibility SELECT ?, actor, event FROM visibility WHERE slot=''",
            [slot],
        )?;
        tx.commit()
    }

    /// An unknown checkpoint must not inherit the previous world's live branch.
    pub fn load_checkpoint(&mut self, checkpoint: Option<&str>) -> Result<()> {
        if let Some(slot) = checkpoint {
            match self.restore(slot) {
                Ok(()) => return Ok(()),
                Err(rusqlite::Error::QueryReturnedNoRows) => (),
                Err(error) => return Err(error),
            }
        }
        self.db
            .execute("DELETE FROM visibility WHERE slot=''", [])?;
        self.epoch += 1;
        Ok(())
    }

    pub fn restore(&mut self, slot: &str) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.query_row(
            "SELECT 1 FROM slots WHERE name=? AND name<>''",
            [slot],
            |_| Ok(()),
        )?;
        tx.execute("DELETE FROM visibility WHERE slot=''", [])?;
        tx.execute(
            "INSERT INTO visibility SELECT '', actor, event FROM visibility WHERE slot=?",
            [slot],
        )?;
        tx.commit()?;
        self.epoch += 1;
        Ok(())
    }

    /// Process-local token for work that must be discarded on reload.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sight() -> Result<()> {
        let mut m = Memory::open(":memory:")?;
        m.observe(&["a", "b"], false, "shouting")?;
        m.observe(&["a"], true, "guard struck first")?;
        let a = m.recall("a", 10)?;
        assert_eq!(a[0].kind, "sight");
        assert_eq!(a[0].source, "engine");
        assert_eq!(a[1].kind, "sound");
        assert_eq!(m.recall("b", 10)?, a[1..]);
        Ok(())
    }

    #[test]
    fn voice_context_is_chronological_bounded_and_private_to_each_branch() -> Result<()> {
        let mut m = Memory::open(":memory:")?;
        for i in 0..8 {
            m.remember_turn("a", &format!("q{i}"), &format!("a{i}"))?;
        }
        m.save("before")?;
        m.remember_turn("b", "private", "secret")?;
        m.observe(&["a"], false, "a noise")?;
        m.remember_turn("a", "future", "later")?;
        let visible = m.recent_turns("a")?;
        assert_eq!(visible.len(), 6);
        assert_eq!(visible[0].0, "q3");
        assert_eq!(visible[5].1, "later");
        m.load_checkpoint(Some("before"))?;
        assert!(m.recent_turns("b")?.is_empty());
        assert_eq!(
            m.recent_turns("a")?,
            (2..8)
                .map(|i| (format!("q{i}"), format!("a{i}")))
                .collect::<Vec<_>>()
        );
        m.load_checkpoint(None)?;
        assert!(m.recent_turns("a")?.is_empty());
        Ok(())
    }

    #[test]
    fn absent() -> Result<()> {
        let mut m = Memory::open(":memory:")?;
        let hit = m.observe(&["a"], true, "fight")?;
        assert!(m.recall("b", 10)?.is_empty());
        assert!(m.retell("b", "c", hit).is_err());
        assert!(m.recall("c", 10)?.is_empty());
        m.retell("a", "b", hit)?;
        assert_eq!(m.recall("b", 10)?[0].text, "fight");
        Ok(())
    }

    #[test]
    fn rumour() -> Result<()> {
        let mut m = Memory::open(":memory:")?;
        let hit = m.observe(&["a"], true, "fight")?;
        let report = m.retell("a", "b", hit)?;
        let second = m.retell("b", "c", report)?;
        assert_eq!(
            m.recall("c", 10)?,
            [Observation {
                id: second,
                kind: "rumour".into(),
                source: "b".into(),
                text: "fight".into(),
                cause: Some(report),
            }]
        );
        assert!(m.retell("c", "d", report).is_err());
        Ok(())
    }

    #[test]
    fn summary() -> Result<()> {
        let mut m = Memory::open(":memory:")?;
        let first = m.observe(&["a"], true, "struck")?;
        let second = m.observe(&["b"], false, "shouted")?;
        for round in 1..=2 {
            for _ in 0..31 {
                m.remember_turn("a", "question A", "reply A")?;
                m.remember_turn("b", "question B", "reply B")?;
            }
            for (npc, kind, event) in [("a", "sight", first), ("b", "sound", second)] {
                let folded = m.summary(npc)?;
                assert_eq!(folded.len(), 2);
                assert_eq!(folded[0].kind, kind);
                assert_eq!(folded[0].latest_id, event);
                assert_eq!(folded[1].count, 31 * round - 10);
                let full = m.recall(npc, 100)?;
                assert_eq!(full.len() as i64, 31 * round + 1);
                assert_eq!(full.last().unwrap().id, event);
            }
        }
        Ok(())
    }

    #[test]
    fn restore() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir_in(".")?;
        let path = dir.path().join("world.sqlite");
        let mut m = Memory::open(&path)?;
        m.save("A")?;
        let event = m.observe(&["a"], true, "fight")?;
        m.remember_turn("a", "Who?", "The guard.")?;
        let queued_audio_epoch = m.epoch();
        m.save("B")?;
        assert!(m.restore("missing").is_err());
        assert_eq!(m.epoch(), queued_audio_epoch);
        m.restore("A")?;
        assert_ne!(queued_audio_epoch, m.epoch());
        assert!(m.recall("a", 100)?.is_empty());
        assert!(m.last_turn("a")?.is_none());
        assert!(m.retell("a", "b", event).is_err());
        m.remember_turn("a", "Who?", "I don't know.")?;
        drop(m);
        let mut m = Memory::open(path)?;
        assert_eq!(m.last_turn("a")?.unwrap().1, "I don't know.");
        m.restore("B")?;
        assert_eq!(
            m.last_turn("a")?,
            Some(("Who?".into(), "The guard.".into()))
        );
        assert_eq!(m.last_turn("b")?, None);
        Ok(())
    }
}
