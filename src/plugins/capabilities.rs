//! A trusted plugin owns the syntax of its fields. All providers produce the
//! same restricted declarations, including the built-in JSON vocabulary.
use super::{valid_name, Constraints, Document, Object, Rule};
use crate::foreground::{Access, Budget, Plugin, Requirements};
use anyhow::{ensure, Context, Result};
use serde::{de, Deserialize, Deserializer};
use serde_json::{json, value::RawValue, Value};
use std::collections::{hash_map::Entry, BTreeMap, HashMap};
use std::rc::Rc;

/// Match the executable basename and arguments without the executable.
pub type Matcher = Box<dyn Fn(&str, &[String]) -> bool>;

pub struct Capability {
    field: &'static str,
    compiler: Compiler,
}

enum Compiler {
    Command,
    Prefix,
    Marker,
    Condition(fn(&RawValue) -> Result<Matcher>),
    Effects(fn(&RawValue) -> Result<Vec<Effect>>),
}

impl Capability {
    pub const fn condition(field: &'static str, compile: fn(&RawValue) -> Result<Matcher>) -> Self {
        Self {
            field,
            compiler: Compiler::Condition(compile),
        }
    }

    pub const fn effect(
        field: &'static str,
        compile: fn(&RawValue) -> Result<Vec<Effect>>,
    ) -> Self {
        Self {
            field,
            compiler: Compiler::Effects(compile),
        }
    }
}

pub enum Effect {
    MaxWorkers(usize),
    WorkerEnv(String),
    Hook,
    IsolatedPorts,
    Require(Request),
}

#[derive(Clone, PartialEq, Eq)]
pub enum Request {
    Lock(Lock),
    Quota(Quota),
    Budget(Budget),
}

impl Request {
    pub(crate) fn apply(&self, out: &mut Requirements) -> Result<()> {
        match self {
            Self::Lock(l) => out.lock(&l.key, l.access),
            Self::Quota(q) => out.quota(&q.pool, &q.purpose, q.count),
            Self::Budget(b) => out.budget(b.min, b.max, b.mib),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lock {
    pub key: String,
    pub access: Access,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quota {
    pub pool: String,
    pub purpose: String,
    pub count: u32,
}

const BUILTINS: &[Capability] = &[
    Capability {
        field: "command",
        compiler: Compiler::Command,
    },
    Capability {
        field: "args_prefix",
        compiler: Compiler::Prefix,
    },
    Capability {
        field: "marker",
        compiler: Compiler::Marker,
    },
    Capability::condition("arg_before_separator", |raw| {
        let arg: String = serde_json::from_str(raw.get())?;
        ensure!(
            !arg.is_empty() && arg != "--" && !arg.contains('\0'),
            "expected an argument before --"
        );
        Ok(Box::new(move |_, args| {
            args.iter().take_while(|s| *s != "--").any(|s| s == &arg)
        }))
    }),
    Capability::effect("max_workers", |raw| {
        Ok(vec![Effect::MaxWorkers(serde_json::from_str(raw.get())?)])
    }),
    Capability::effect("worker_env", |raw| {
        Ok(serde_json::from_str::<Vec<String>>(raw.get())?
            .into_iter()
            .map(Effect::WorkerEnv)
            .collect())
    }),
    Capability::effect("hook", |raw| {
        Ok(serde_json::from_str::<bool>(raw.get())?
            .then_some(Effect::Hook)
            .into_iter()
            .collect())
    }),
    Capability::effect("isolated_ports", |raw| {
        Ok(serde_json::from_str::<bool>(raw.get())?
            .then_some(Effect::IsolatedPorts)
            .into_iter()
            .collect())
    }),
    Capability::effect("locks", |raw| {
        Ok(serde_json::from_str::<Vec<Object<Lock>>>(raw.get())?
            .into_iter()
            .map(|Object(l)| Effect::Require(Request::Lock(l)))
            .collect())
    }),
    Capability::effect("quotas", |raw| {
        Ok(serde_json::from_str::<Vec<Object<Quota>>>(raw.get())?
            .into_iter()
            .map(|Object(q)| Effect::Require(Request::Quota(q)))
            .collect())
    }),
    Capability::effect("budget", |raw| {
        let Object(budget) = serde_json::from_str(raw.get())?;
        Ok(vec![Effect::Require(Request::Budget(budget))])
    }),
];

pub(crate) struct Catalog(Vec<(&'static str, &'static Capability)>);

impl Catalog {
    pub fn new(plugins: &[&dyn Plugin]) -> Result<Self> {
        let mut fields = Vec::new();
        let mut names = std::collections::HashSet::new();
        for (provider, capabilities) in std::iter::once(("devq", BUILTINS))
            .chain(plugins.iter().map(|p| (p.id(), p.capabilities())))
        {
            for capability in capabilities {
                let field = capability.field;
                ensure!(valid_name(field), "invalid capability {field:?}");
                ensure!(
                    names.insert(field),
                    "duplicate or reserved capability {field:?}"
                );
                fields.push((provider, capability));
            }
        }
        Ok(Self(fields))
    }

    pub fn describe(&self) -> Value {
        self.0
            .iter()
            .map(|(provider, c)| {
                let kind = if matches!(c.compiler, Compiler::Effects(_)) {
                    "effect"
                } else {
                    "condition"
                };
                json!({"field":c.field,"provider":provider,"kind":kind})
            })
            .collect()
    }

    pub(super) fn compile(&self, doc: Document<'_>) -> Result<super::Plugin> {
        let mut templates = BTreeMap::new();
        for (name, value) in doc.templates.0 {
            ensure!(valid_name(&name), "invalid template name {name:?}");
            let mut constraints = self
                .constraints(value)
                .with_context(|| format!("template {name}"))?;
            constraints.template = Some(name.clone());
            templates.insert(name, Rc::new(constraints));
        }
        // Exact JSON slices share validated effects within this document.
        // Named templates keep their own identity for rule traces.
        let mut inline = HashMap::new();
        let rules = doc
            .rules
            .into_iter()
            .enumerate()
            .map(|(index, Object(row))| {
                self.row(row, &templates, &mut inline)
                    .with_context(|| format!("rule {}", index + 1))
            })
            .collect::<Result<_>>()?;
        Ok(super::Plugin {
            name: doc.name,
            enabled: doc.enabled,
            rules,
        })
    }

    fn row<'a>(
        &self,
        Row { mut when, require }: Row<'a>,
        templates: &BTreeMap<String, Rc<Constraints>>,
        inline: &mut HashMap<&'a str, Rc<Constraints>>,
    ) -> Result<Rule> {
        let require = if require.get().starts_with('"') {
            let name: String = serde_json::from_str(require.get())?;
            templates
                .get(&name)
                .with_context(|| format!("unknown template {name:?}"))?
                .clone()
        } else {
            match inline.entry(require.get()) {
                Entry::Occupied(e) => Rc::clone(e.get()),
                Entry::Vacant(e) => Rc::clone(e.insert(Rc::new(self.constraints(require)?))),
            }
        };
        let mut rule = Rule {
            command: None,
            args_prefix: Vec::new(),
            marker: None,
            conditions: Vec::new(),
            require,
        };
        for (_, c) in &self.0 {
            let Some(value) = when.take(c.field) else {
                continue;
            };
            match c.compiler {
                Compiler::Command => {
                    rule.command = Some(serde_json::from_str(value.get()).context(c.field)?)
                }
                Compiler::Prefix => {
                    rule.args_prefix = serde_json::from_str(value.get()).context(c.field)?
                }
                Compiler::Marker => {
                    rule.marker = Some(serde_json::from_str(value.get()).context(c.field)?)
                }
                Compiler::Condition(compile) => {
                    rule.conditions.push(compile(value).context(c.field)?)
                }
                Compiler::Effects(_) => anyhow::bail!("{} belongs in require", c.field),
            }
        }
        if let Some((field, _)) = when.0.first() {
            anyhow::bail!("unknown condition {field:?}");
        }
        rule.validate()?;
        Ok(rule)
    }

    fn constraints(&self, raw: &RawValue) -> Result<Constraints> {
        let mut raw: Fields = serde_json::from_str(raw.get())?;
        let mut rule = Constraints::default();
        let mut check = Requirements::default();
        for (_, c) in &self.0 {
            let Some(value) = raw.take(c.field) else {
                continue;
            };
            let Compiler::Effects(compile) = c.compiler else {
                anyhow::bail!("{} belongs in when", c.field)
            };
            let effects = compile(value).context(c.field)?;
            if effects.is_empty() {
                continue;
            }
            rule.fields.push(c.field);
            for effect in effects {
                match effect {
                    Effect::MaxWorkers(n) => {
                        ensure!((1..=i32::MAX as usize).contains(&n), "invalid max_workers");
                        check.budget(1, n as u32, 1)?;
                        rule.max_workers = Some(n.min(rule.max_workers.unwrap_or(n)));
                    }
                    Effect::WorkerEnv(key) => {
                        if !rule.worker_env.contains(&key) {
                            check.worker_limit(&key)?;
                            rule.worker_env.push(key);
                        }
                    }
                    Effect::Hook => rule.hook = true,
                    Effect::IsolatedPorts => rule.isolated_ports = true,
                    Effect::Require(request) => {
                        request.apply(&mut check).with_context(|| c.field)?;
                        rule.requests.push(request);
                    }
                }
            }
        }
        if let Some((field, _)) = raw.0.first() {
            anyhow::bail!("unknown field {field:?}");
        }
        ensure!(!rule.fields.is_empty(), "rule has no scheduling effect");
        Ok(rule)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Row<'a> {
    #[serde(borrow)]
    when: Fields<'a>,
    #[serde(borrow)]
    require: &'a RawValue,
}

// Keep each value intact for its typed decoder. A Value map would silently
// overwrite duplicate keys, including keys inside a lock or budget object.
#[derive(Default, Deserialize)]
pub(super) struct Fields<'a>(
    #[serde(borrow, deserialize_with = "unique_fields")] pub(super) Vec<(String, &'a RawValue)>,
);

impl<'a> Fields<'a> {
    // Each row typically has just one or two fields. Consume them in provider order.
    fn take(&mut self, key: &str) -> Option<&'a RawValue> {
        let i = self.0.iter().position(|(name, _)| name == key)?;
        Some(self.0.swap_remove(i).1)
    }
}

fn unique_fields<'de, D: Deserializer<'de>>(
    de: D,
) -> Result<Vec<(String, &'de RawValue)>, D::Error> {
    struct Fields;
    impl<'de> de::Visitor<'de> for Fields {
        type Value = Vec<(String, &'de RawValue)>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a plugin rule object")
        }
        fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut fields = Vec::new();
            while let Some(pair) = map.next_entry::<String, &RawValue>()? {
                fields.push(pair);
            }
            fields.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            for pair in fields.windows(2) {
                if pair[0].0 == pair[1].0 {
                    return Err(de::Error::custom(format!(
                        "duplicate field {:?}",
                        pair[0].0
                    )));
                }
            }
            Ok(fields)
        }
    }
    de.deserialize_map(Fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Extra(&'static [Capability]);
    impl Plugin for Extra {
        fn id(&self) -> &'static str {
            "example"
        }
        fn revision(&self) -> &str {
            "1"
        }
        fn capabilities(&self) -> &'static [Capability] {
            self.0
        }
    }

    #[test]
    fn registrations_are_unique_across_selectors_and_effects() {
        const BAD: &[Capability] = &[Capability::effect("command", |_| Ok(vec![Effect::Hook]))];
        const DUP: &[Capability] = &[
            Capability::condition("test", |_| Ok(Box::new(|_, _| true))),
            Capability::effect("test", |_| Ok(vec![Effect::Hook])),
        ];
        assert!(Catalog::new(&[&Extra(BAD)]).is_err());
        assert!(Catalog::new(&[&Extra(DUP)]).is_err());
        assert!(Catalog::new(&[&Extra(&DUP[..1]), &Extra(&DUP[1..])]).is_err());
    }

    #[test]
    fn repeated_constraints_compile_once_but_each_row_still_matches_and_validates() -> Result<()> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        const EXTRA: &[Capability] = &[Capability::effect("limit", |raw| {
            CALLS.fetch_add(1, Ordering::Relaxed);
            Ok(vec![Effect::MaxWorkers(serde_json::from_str(raw.get())?)])
        })];
        let catalog = Catalog::new(&[&Extra(EXTRA)])?;
        let doc = r#"{"version":4,"name":"suite","rules":[
            {"when":{"command":"check"},"require":{"limit":2,"hook":true}},
            {"when":{"command":"other"},"require":{"limit":1}},
            {"when":{"command":"check","args_prefix":["test"]},"require":{"limit":2,"hook":true}}
        ]}"#;
        let load =
            |text: &str| crate::plugins::compiled(std::iter::once(text.as_bytes()), &catalog);
        let registry = load(doc)?;
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);
        let args = ["check", "test"].map(String::from);
        let matched = registry.evaluate(&args, || None, true);
        assert_eq!(matched.max_workers, Some(2));
        assert_eq!(
            matched.sources.unwrap(),
            vec![
                json!({"plugin":"suite","rule":1,"effects":["hook","limit"]}),
                json!({"plugin":"suite","rule":3,"effects":["hook","limit"]}),
            ]
        );
        let invalid = doc.replace(r#""command":"check","args_prefix""#, r#""args_prefix""#);
        assert!(format!("{:#}", load(&invalid).err().unwrap()).contains("hook requires a command"));
        Ok(())
    }

    #[test]
    fn frozen_rules_can_combine_custom_matchers_and_effects() -> Result<()> {
        const EXTRA: &[Capability] = &[
            Capability::condition("last_arg", |raw| {
                let expected: String = serde_json::from_str(raw.get())?;
                Ok(Box::new(move |_, args| args.last() == Some(&expected)))
            }),
            Capability::effect("test_suite", |raw| {
                let max = serde_json::from_str(raw.get())?;
                Ok(vec![Effect::MaxWorkers(max), Effect::Hook])
            }),
        ];
        let doc = br#"{"version":4,"name":"suite","rules":[{"when":{"command":"tool","last_arg":"test"},"require":{"test_suite":2}}]}"#;
        let catalog = Catalog::new(&[&Extra(EXTRA)])?;
        let load = |c: &Catalog| crate::plugins::compiled(std::iter::once(doc.as_slice()), c);
        assert!(load(&Catalog::new(&[])?).is_err());
        let registry = load(&catalog)?;
        let args = ["tool", "--flag", "test"].map(String::from);
        assert!(registry.requires_hook(&args, || None));
        assert!(!registry.requires_hook(&["tool", "test", "--flag"].map(String::from), || None));
        let effects = registry.evaluate(&args, || None, true);
        assert_eq!(effects.max_workers, Some(2));
        assert_eq!(
            effects.sources.unwrap()[0]["effects"],
            json!(["test_suite"])
        );
        Ok(())
    }
}
