//! One session per turn. Only trusted, cooperative adapters implement Tool.
//! Never deserialize Scope from a model response or expose host services to a tool.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

pub type Schema = BTreeMap<String, Kind>;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Text,
    Integer,
    Number,
    Boolean,
}

// Closed, flat records. Every declared field is required.
fn conforms(schema: &Schema, value: &Value) -> bool {
    let Some(fields) = value.as_object() else {
        return false;
    };
    fields.len() == schema.len()
        && schema.iter().all(|(key, kind)| {
            fields.get(key).is_some_and(|v| match kind {
                Kind::Text => v.as_str().is_some_and(|s| s.len() <= 4096),
                Kind::Integer => v.is_i64() || v.is_u64(),
                Kind::Number => v.is_number(),
                Kind::Boolean => v.is_boolean(),
            })
        })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Descriptor {
    /// Fully qualified name such as "example.search".
    pub name: String,
    pub version: u16,
    pub provider: String,
    pub description: String,
    pub input: Schema,
    pub output: Schema,
    pub preconditions: BTreeSet<String>,
    pub permissions: BTreeSet<String>,
    pub effects: BTreeSet<String>,
    pub events: BTreeSet<String>,
    pub consent: bool,
    pub poi: Option<String>,
}

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        })
}

impl Descriptor {
    fn valid(&self) -> bool {
        self.version > 0
            && self.name.contains('.')
            && identifier(&self.name)
            && identifier(&self.provider)
            && !self.description.trim().is_empty()
            && self.description.len() <= 1024
            && self.poi.as_deref().is_none_or(identifier)
            && (self.effects.is_empty() || !self.permissions.is_empty())
            && [&self.input, &self.output]
                .iter()
                .all(|schema| schema.len() <= 32 && schema.keys().all(|key| identifier(key)))
            && [
                &self.preconditions,
                &self.permissions,
                &self.effects,
                &self.events,
            ]
            .iter()
            .all(|set| set.len() <= 32 && set.iter().all(|s| identifier(s)))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub version: u16,
    pub input: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outcome {
    pub output: Value,
    pub events: Vec<String>,
}

#[derive(Debug, Default, Clone)]
pub struct Scope {
    pub actor: String,
    pub scene: String,
    pub permissions: BTreeSet<String>,
    pub facts: BTreeSet<String>,
    pub consents: BTreeSet<String>,
}

impl Scope {
    fn consent_key(&self, call: &Call) -> String {
        serde_json::to_string(&(&self.actor, &self.scene, call)).expect("serializable tool call")
    }

    /// The host calls this only after the player approves the exact proposed call.
    pub fn approve(&mut self, call: &Call) {
        self.consents.insert(self.consent_key(call));
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_calls: usize,
    pub max_depth: usize,
    pub timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_calls: 16,
            max_depth: 4,
            timeout: Duration::from_secs(2),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidDescriptor,
    Duplicate,
    Unknown,
    Version,
    InvalidInput,
    InvalidOutput,
    Unavailable,
    Denied,
    Consent,
    Cycle,
    Depth,
    TooManyCalls,
    Timeout,
    Failed,
    Unverified,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "tool error: {self:?}")
    }
}
impl std::error::Error for Error {}

pub trait Tool {
    fn descriptor(&self) -> Descriptor;
    fn available(&self, scope: &Scope) -> bool;
    /// Bound any I/O by ctx.remaining(). Never publish events directly.
    fn invoke(&self, input: &Value, ctx: &mut Context<'_>) -> Result<Outcome, Error>;
    /// Check the authoritative postcondition, not just the provider's return code.
    fn verify(&self, scope: &Scope, input: &Value, outcome: &Outcome) -> bool;
}

struct Entry {
    spec: Descriptor,
    tool: Box<dyn Tool>,
}

#[derive(Default)]
pub struct Registry {
    entries: BTreeMap<String, BTreeMap<u16, Entry>>,
}

impl Registry {
    pub fn register(&mut self, tool: impl Tool + 'static) -> Result<(), Error> {
        let spec = tool.descriptor();
        if !spec.valid() {
            return Err(Error::InvalidDescriptor);
        }
        let versions = self.entries.entry(spec.name.clone()).or_default();
        if versions.contains_key(&spec.version) {
            return Err(Error::Duplicate);
        }
        if versions.values().any(|e| e.spec.provider != spec.provider) {
            return Err(Error::Denied);
        }
        versions.insert(
            spec.version,
            Entry {
                spec,
                tool: Box::new(tool),
            },
        );
        Ok(())
    }

    pub fn session(&self, scope: Scope, limits: Limits) -> Session<'_> {
        Session {
            registry: self,
            scope,
            budget: Budget {
                limits,
                start: Instant::now(),
                attempts: 0,
                stack: Vec::new(),
                ids: BTreeSet::new(),
                writes: BTreeSet::new(),
            },
        }
    }

    fn dispatch(
        &self,
        host: &Scope,
        budget: &mut Budget,
        parent: Option<&Descriptor>,
        call: Call,
    ) -> Result<Outcome, Error> {
        budget.check()?;
        if budget.attempts >= budget.limits.max_calls {
            return Err(Error::TooManyCalls);
        }
        budget.attempts += 1;
        if !identifier(&call.id) || !identifier(&call.name) {
            return Err(Error::InvalidInput);
        }
        if !budget.ids.insert(call.id.clone()) {
            return Err(Error::Duplicate);
        }
        if budget.stack.contains(&call.name) {
            return Err(Error::Cycle);
        }
        if budget.stack.len() >= budget.limits.max_depth.min(16) {
            return Err(Error::Depth);
        }
        let entry = self
            .entries
            .get(&call.name)
            .ok_or(Error::Unknown)?
            .get(&call.version)
            .ok_or(Error::Version)?;
        let spec = &entry.spec;
        if !conforms(&spec.input, &call.input) {
            return Err(Error::InvalidInput);
        }
        if parent.is_some_and(|p| {
            !spec.permissions.is_subset(&p.permissions)
                || !spec.effects.is_subset(&p.effects)
                || !spec.events.is_subset(&p.events)
        }) {
            return Err(Error::Denied);
        }
        let visible = entry.visible_scope(host)?;
        if spec.consent && !host.consents.contains(&host.consent_key(&call)) {
            return Err(Error::Consent);
        }
        budget.check()?;
        // Reserve before invoking. Even an ambiguous failure must not trigger a retry.
        if !spec.effects.is_empty()
            && !budget
                .writes
                .insert((call.name.clone(), call.input.to_string()))
        {
            return Err(Error::Duplicate);
        }
        budget.stack.push(call.name);
        let result = entry.tool.invoke(
            &call.input,
            &mut Context {
                registry: self,
                host,
                visible: &visible,
                parent: spec,
                budget,
            },
        );
        budget.stack.pop();
        budget.check()?;
        let outcome = result?;
        if !conforms(&spec.output, &outcome.output)
            || outcome.events.len() > spec.events.len()
            || !outcome
                .events
                .iter()
                .all(|event| spec.events.contains(event))
            || outcome.events.iter().collect::<BTreeSet<_>>().len() != outcome.events.len()
        {
            return Err(Error::InvalidOutput);
        }
        if !entry.tool.verify(&visible, &call.input, &outcome) {
            return Err(Error::Unverified);
        }
        budget.check()?;
        Ok(outcome)
    }
}

impl Entry {
    fn visible_scope(&self, scope: &Scope) -> Result<Scope, Error> {
        if !self.spec.permissions.is_subset(&scope.permissions) {
            return Err(Error::Denied);
        }
        if scope.actor.is_empty()
            || scope.scene.is_empty()
            || !self.spec.preconditions.is_subset(&scope.facts)
        {
            return Err(Error::Unavailable);
        }
        let visible = Scope {
            actor: scope.actor.clone(),
            scene: scope.scene.clone(),
            facts: scope.facts.clone(),
            permissions: self.spec.permissions.clone(),
            consents: BTreeSet::new(),
        };
        self.tool
            .available(&visible)
            .then_some(visible)
            .ok_or(Error::Unavailable)
    }
}

struct Budget {
    limits: Limits,
    start: Instant,
    attempts: usize,
    stack: Vec<String>,
    ids: BTreeSet<String>,
    writes: BTreeSet<(String, String)>,
}

impl Budget {
    fn remaining(&self) -> Duration {
        self.limits.timeout.saturating_sub(self.start.elapsed())
    }

    fn check(&self) -> Result<(), Error> {
        if self.remaining().is_zero() {
            Err(Error::Timeout)
        } else {
            Ok(())
        }
    }
}

pub struct Session<'a> {
    registry: &'a Registry,
    scope: Scope,
    budget: Budget,
}

impl Session<'_> {
    /// Eligible proposals, including those still requiring individual consent.
    pub fn available(&self) -> Vec<&Descriptor> {
        self.registry
            .entries
            .values()
            .flat_map(|versions| versions.values())
            .take_while(|_| self.budget.check().is_ok())
            .filter(|entry| entry.visible_scope(&self.scope).is_ok())
            .map(|entry| &entry.spec)
            .collect()
    }

    pub fn execute(&mut self, call: Call) -> Result<Outcome, Error> {
        self.registry
            .dispatch(&self.scope, &mut self.budget, None, call)
    }
}

pub struct Context<'a> {
    registry: &'a Registry,
    host: &'a Scope,
    visible: &'a Scope,
    parent: &'a Descriptor,
    budget: &'a mut Budget,
}

impl Context<'_> {
    pub fn scope(&self) -> &Scope {
        self.visible
    }
    pub fn remaining(&self) -> Duration {
        self.budget.remaining()
    }
    pub fn call(&mut self, call: Call) -> Result<Outcome, Error> {
        self.registry
            .dispatch(self.host, self.budget, Some(self.parent), call)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{cell::Cell, rc::Rc};

    fn scope() -> Scope {
        Scope {
            actor: "a".into(),
            scene: "s".into(),
            facts: ["ready".into()].into(),
            permissions: ["read".into(), "write".into()].into(),
            ..Scope::default()
        }
    }

    fn call(name: &str, id: &str) -> Call {
        Call {
            name: name.into(),
            version: 1,
            id: id.into(),
            input: json!({"value": 7}),
        }
    }

    #[derive(Clone)]
    struct Mock {
        spec: Descriptor,
        next: Option<Call>,
        result: Outcome,
        verified: bool,
        calls: Rc<Cell<usize>>,
    }

    impl Mock {
        fn new(name: &str) -> Self {
            Self {
                spec: Descriptor {
                    name: name.into(),
                    version: 1,
                    provider: "demo".into(),
                    description: "Test provider".into(),
                    input: [("value".into(), Kind::Integer)].into(),
                    output: [("ok".into(), Kind::Boolean)].into(),
                    preconditions: ["ready".into()].into(),
                    permissions: ["read".into()].into(),
                    poi: Some("example.offer".into()),
                    ..Descriptor::default()
                },
                result: Outcome {
                    output: json!({"ok":true}),
                    events: vec![],
                },
                next: None,
                verified: true,
                calls: Rc::default(),
            }
        }
    }

    impl Tool for Mock {
        fn descriptor(&self) -> Descriptor {
            self.spec.clone()
        }
        fn available(&self, s: &Scope) -> bool {
            s.actor == "a" && s.scene == "s"
        }
        fn invoke(&self, _: &Value, ctx: &mut Context<'_>) -> Result<Outcome, Error> {
            assert_eq!(ctx.scope().permissions, self.spec.permissions);
            assert!(ctx.scope().consents.is_empty());
            self.calls.set(self.calls.get() + 1);
            match &self.next {
                Some(child) => ctx.call(child.clone()),
                None => Ok(self.result.clone()),
            }
        }
        fn verify(&self, _: &Scope, _: &Value, _: &Outcome) -> bool {
            self.verified
        }
    }

    #[test]
    fn versioned_closed_contracts() {
        let mut r = Registry::default();
        assert_eq!(r.register(Mock::new("bad")), Err(Error::InvalidDescriptor));
        let mut lookup = Mock::new("demo.lookup");
        let desc = serde_json::to_value(&lookup.spec).unwrap();
        lookup.spec = serde_json::from_value(desc).unwrap();
        r.register(lookup.clone()).unwrap();
        assert_eq!(r.register(lookup.clone()), Err(Error::Duplicate));
        lookup.spec.version = 2;
        lookup.spec.provider = "other".into();
        assert_eq!(r.register(lookup), Err(Error::Denied));
        let mut s = r.session(scope(), Limits::default());
        let mut request = serde_json::to_value(call("demo.lookup", "1")).unwrap();
        request["scene"] = json!("foreign");
        assert!(serde_json::from_value::<Call>(request).is_err());
        let mut c = call("demo.lookup", "1");
        c.version = 2;
        assert_eq!(s.execute(c).unwrap_err(), Error::Version);
        for (i, input) in [
            json!({}),
            json!({"value":1, "extra":false}),
            json!({"value":2.5}),
        ]
        .into_iter()
        .enumerate()
        {
            let mut c = call("demo.lookup", &format!("bad{i}"));
            c.input = input;
            assert_eq!(s.execute(c).unwrap_err(), Error::InvalidInput);
        }
        let c = call("demo.lookup", "ok");
        assert!(s.execute(c.clone()).is_ok());
        assert_eq!(s.execute(c).unwrap_err(), Error::Duplicate);
    }

    #[test]
    fn visibility_and_exact_consent() {
        let mut r = Registry::default();
        let mut item = Mock::new("demo.change");
        item.spec.consent = true;
        r.register(item).unwrap();
        let request = call("demo.change", "1");
        let mut host = scope();
        host.approve(&request);
        for invalid in [
            Scope {
                actor: "b".into(),
                ..host.clone()
            },
            Scope {
                scene: "t".into(),
                ..host.clone()
            },
            Scope {
                facts: BTreeSet::new(),
                ..host.clone()
            },
            Scope {
                permissions: BTreeSet::new(),
                ..host.clone()
            },
        ] {
            let mut s = r.session(invalid, Limits::default());
            assert!(s.available().is_empty());
            assert!(s.execute(request.clone()).is_err());
        }
        let mut forged = request.clone();
        forged.input = json!({"value":8});
        assert_eq!(
            r.session(host.clone(), Limits::default())
                .execute(forged)
                .unwrap_err(),
            Error::Consent
        );
        let mut s = r.session(host, Limits::default());
        assert_eq!(s.available()[0].poi.as_deref(), Some("example.offer"));
        s.execute(request).unwrap();
    }

    fn nested(child: Mock, limits: Limits) -> Result<Outcome, Error> {
        let mut r = Registry::default();
        let mut parent = Mock::new("demo.parent");
        parent.next = Some(call("demo.child", "2"));
        r.register(parent)?;
        r.register(child)?;
        r.session(scope(), limits).execute(call("demo.parent", "1"))
    }

    #[test]
    fn nested_limits_and_cycles() {
        let mut child = Mock::new("demo.child");
        assert!(nested(child.clone(), Limits::default()).is_ok());
        for (limits, err) in [
            (
                Limits {
                    max_calls: 1,
                    ..Limits::default()
                },
                Error::TooManyCalls,
            ),
            (
                Limits {
                    max_depth: 1,
                    ..Limits::default()
                },
                Error::Depth,
            ),
            (
                Limits {
                    timeout: Duration::ZERO,
                    ..Limits::default()
                },
                Error::Timeout,
            ),
        ] {
            assert_eq!(nested(child.clone(), limits).unwrap_err(), err);
        }
        child.next = Some(call("demo.parent", "3"));
        assert_eq!(nested(child, Limits::default()).unwrap_err(), Error::Cycle);
    }

    #[test]
    fn nested_no_escalation_or_consent_bypass() {
        let mut child = Mock::new("demo.child");
        for set in [
            "permissions",
            "effects",
            "events",
            "consent",
            "preconditions",
        ] {
            let mut spec = child.spec.clone();
            let expected = match set {
                "permissions" => {
                    spec.permissions.insert("write".into());
                    Error::Denied
                }
                "effects" => {
                    spec.effects.insert("write".into());
                    Error::Denied
                }
                "events" => {
                    spec.events.insert("published".into());
                    Error::Denied
                }
                "consent" => {
                    spec.consent = true;
                    Error::Consent
                }
                _ => {
                    spec.preconditions.insert("missing".into());
                    Error::Unavailable
                }
            };
            assert_eq!(
                nested(
                    Mock {
                        spec,
                        ..child.clone()
                    },
                    Limits::default()
                )
                .unwrap_err(),
                expected
            );
        }
        assert_eq!(child.calls.get(), 0);
        child.result.events.push("undeclared".into());
        assert_eq!(
            nested(child, Limits::default()).unwrap_err(),
            Error::InvalidOutput
        );
    }

    #[test]
    fn ambiguous_write_is_not_repeated() {
        let mut r = Registry::default();
        let mut item = Mock::new("demo.update");
        item.spec.effects.insert("modified".into());
        item.verified = false;
        r.register(item.clone()).unwrap();
        let mut s = r.session(scope(), Limits::default());
        assert_eq!(
            s.execute(call("demo.update", "1")).unwrap_err(),
            Error::Unverified
        );
        assert_eq!(
            s.execute(call("demo.update", "2")).unwrap_err(),
            Error::Duplicate
        );
        assert_eq!(item.calls.get(), 1);
    }
}
