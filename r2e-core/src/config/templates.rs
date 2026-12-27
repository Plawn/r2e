//! Two-phase placeholder resolution and compiled template dependency graph.
//!
//! - **Phase 2a (bootstrap):** resolves `env:`, `file:` (tainted as
//!   [`ConfigValue::Secret`]), and plain `${VAR}` / `${VAR:default}` while
//!   leaving `${<registered_prefix>:...}` placeholders untouched so external
//!   [`SecretProvider`](super::SecretProvider)s can read their own configuration
//!   from `application.yaml`.
//! - **Phase 2c (async secret resolution):** compiles every remaining string
//!   containing registered-prefix placeholders into a [`ValueTemplate`], batch-
//!   resolves all unique references per provider via
//!   [`SecretSource::resolve_batch`], renders every impacted config value as
//!   [`ConfigValue::Secret`], and builds [`SecretGraphData`] so runtime secret
//!   rotations and on-demand refreshes automatically re-render every dependent
//!   `LiveConfig` key.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::SystemTime;

use super::secret_string::SecretString;
use super::secrets::{
    closing_brace, DefaultSecretResolver, Missing, SecretRef, SecretResolver, SecretSource,
    MAX_DEPTH,
};
use super::{ConfigError, ConfigValue};

/// Current cached value + last error of one external secret reference.
#[derive(Clone, Default)]
pub(crate) struct SecretEntry {
    pub(crate) value: Option<SecretString>,
    pub(crate) last_error: Option<String>,
}

/// Metadata about one registered secret source needed during template compilation.
#[derive(Clone)]
pub(crate) struct ConnectedSource {
    pub(crate) supports_default: bool,
    pub(crate) source: Arc<dyn SecretSource>,
}

/// Compiled template for one string containing at least one external secret reference.
#[derive(Clone)]
pub(crate) struct StringTemplate {
    pub(crate) parts: Vec<TemplatePart>,
    /// True if a `file:` secret also contributed to one of the literal segments.
    pub(crate) tainted_literal: bool,
}

#[derive(Clone)]
pub(crate) enum TemplatePart {
    Literal(String),
    Secret {
        secret_ref: SecretRef,
        /// Optional fallback template rendered when `secret_ref` is absent.
        fallback: Option<Box<StringTemplate>>,
    },
}

#[derive(Clone)]
pub(crate) enum ValueTemplate {
    String(StringTemplate),
    List(Vec<ItemTemplate>),
    Map(HashMap<String, ItemTemplate>),
}

#[derive(Clone)]
pub(crate) enum ItemTemplate {
    Dynamic(ValueTemplate),
    Static(ConfigValue),
}

impl StringTemplate {
    pub(crate) fn collect_refs(&self, out: &mut Vec<SecretRef>) {
        for part in &self.parts {
            if let TemplatePart::Secret {
                secret_ref,
                fallback,
            } = part
            {
                out.push(secret_ref.clone());
                if let Some(fb) = fallback {
                    fb.collect_refs(out);
                }
            }
        }
    }

    /// Render against `secrets`, recording missing required refs in `missing`.
    /// Returns `(rendered_string, tainted_by_secret)`.
    pub(crate) fn render(
        &self,
        secrets: &HashMap<SecretRef, SecretEntry>,
        missing: &mut Missing,
    ) -> (String, bool) {
        let mut out = String::new();
        let mut tainted = self.tainted_literal;
        for part in &self.parts {
            match part {
                TemplatePart::Literal(lit) => out.push_str(lit),
                TemplatePart::Secret {
                    secret_ref,
                    fallback,
                } => match secrets.get(secret_ref).and_then(|e| e.value.as_ref()) {
                    Some(secret) => {
                        out.push_str(secret.expose_secret());
                        tainted = true;
                    }
                    None => match fallback {
                        Some(fb) => {
                            let (rendered, fb_tainted) = fb.render(secrets, missing);
                            out.push_str(&rendered);
                            tainted |= fb_tainted;
                        }
                        None => {
                            missing.push(secret_ref.to_string());
                        }
                    },
                },
            }
        }
        (out, tainted)
    }

    /// Runtime re-render (returns `None` if a required secret ref has no value).
    pub(crate) fn render_runtime(
        &self,
        secrets: &HashMap<SecretRef, SecretEntry>,
    ) -> Option<ConfigValue> {
        let mut missing = Missing::default();
        let (rendered, tainted) = self.render(secrets, &mut missing);
        if !missing.0.is_empty() {
            return None;
        }
        if tainted {
            Some(ConfigValue::Secret(SecretString::new(rendered)))
        } else {
            Some(ConfigValue::String(rendered))
        }
    }
}

impl ValueTemplate {
    pub(crate) fn collect_refs(&self, out: &mut Vec<SecretRef>) {
        match self {
            ValueTemplate::String(tpl) => tpl.collect_refs(out),
            ValueTemplate::List(items) => {
                for item in items {
                    if let ItemTemplate::Dynamic(t) = item {
                        t.collect_refs(out);
                    }
                }
            }
            ValueTemplate::Map(entries) => {
                for item in entries.values() {
                    if let ItemTemplate::Dynamic(t) = item {
                        t.collect_refs(out);
                    }
                }
            }
        }
    }

    /// Render at boot, accumulating missing refs.
    pub(crate) fn render_boot(
        &self,
        secrets: &HashMap<SecretRef, SecretEntry>,
        missing: &mut Missing,
    ) -> ConfigValue {
        match self {
            ValueTemplate::String(tpl) => {
                let (rendered, tainted) = tpl.render(secrets, missing);
                if tainted {
                    ConfigValue::Secret(SecretString::new(rendered))
                } else {
                    ConfigValue::String(rendered)
                }
            }
            ValueTemplate::List(items) => ConfigValue::List(
                items
                    .iter()
                    .map(|item| match item {
                        ItemTemplate::Dynamic(t) => t.render_boot(secrets, missing),
                        ItemTemplate::Static(v) => v.clone(),
                    })
                    .collect(),
            ),
            ValueTemplate::Map(entries) => ConfigValue::Map(
                entries
                    .iter()
                    .map(|(k, item)| {
                        let v = match item {
                            ItemTemplate::Dynamic(t) => t.render_boot(secrets, missing),
                            ItemTemplate::Static(v) => v.clone(),
                        };
                        (k.clone(), v)
                    })
                    .collect(),
            ),
        }
    }

    /// Re-render at runtime for `LiveConfigRegistry`.
    pub(crate) fn render_runtime(
        &self,
        secrets: &HashMap<SecretRef, SecretEntry>,
    ) -> Option<ConfigValue> {
        match self {
            ValueTemplate::String(tpl) => tpl.render_runtime(secrets),
            ValueTemplate::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        ItemTemplate::Dynamic(t) => out.push(t.render_runtime(secrets)?),
                        ItemTemplate::Static(v) => out.push(v.clone()),
                    }
                }
                Some(ConfigValue::List(out))
            }
            ValueTemplate::Map(entries) => {
                let mut out = HashMap::with_capacity(entries.len());
                for (k, item) in entries {
                    let v = match item {
                        ItemTemplate::Dynamic(t) => t.render_runtime(secrets)?,
                        ItemTemplate::Static(v) => v.clone(),
                    };
                    out.insert(k.clone(), v);
                }
                Some(ConfigValue::Map(out))
            }
        }
    }
}

/// Complete compiled secret dependency graph built at boot and handed to
/// [`LiveConfigRegistry`](super::LiveConfigRegistry).
#[derive(Clone, Default)]
pub(crate) struct SecretGraphData {
    /// Current resolved values + last errors per `SecretRef`.
    pub(crate) secrets: HashMap<SecretRef, SecretEntry>,
    /// Reverse index: `SecretRef` → deduplicated YAML config keys depending on it.
    pub(crate) dependents: HashMap<SecretRef, Vec<String>>,
    /// Forward index: YAML config key → compiled template.
    pub(crate) templates: HashMap<String, ValueTemplate>,
    /// Connected sources by prefix, retained for on-demand refresh & runtime lookup.
    pub(crate) sources: HashMap<String, Arc<dyn SecretSource>>,
    /// Sorted, deduplicated secret names per prefix (handed to `SecretWatchContext`).
    pub(crate) references_by_prefix: HashMap<String, Vec<String>>,
    /// Last successful sync / boot timestamp per prefix (for status introspection).
    pub(crate) last_sync_at: HashMap<String, SystemTime>,
    /// Last provider-level error per prefix, cleared on recovery.
    pub(crate) prefix_errors: HashMap<String, String>,
}

impl SecretGraphData {
    /// All YAML keys dependent on any secret belonging to `prefix`, deduplicated.
    pub(crate) fn keys_for_prefix(&self, prefix: &str) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for (secret_ref, keys) in &self.dependents {
            if secret_ref.prefix == prefix {
                for key in keys {
                    if seen.insert(key.clone()) {
                        out.push(key.clone());
                    }
                }
            }
        }
        out
    }

    /// All secret refs referenced by `key` (deduplicated, preserving order).
    pub(crate) fn refs_for_key(&self, key: &str) -> Vec<SecretRef> {
        let Some(tpl) = self.templates.get(key) else {
            return Vec::new();
        };
        let mut raw = Vec::new();
        tpl.collect_refs(&mut raw);
        let mut seen = HashSet::new();
        raw.into_iter()
            .filter(|r| seen.insert(r.clone()))
            .collect()
    }
}

/// Well-known secret provider schemes that should emit a loud warning if they
/// silently fall back to their `:default` segment because no provider was
/// registered for that prefix (prevents e.g. `${infisical:DB_PASS}` silently
/// evaluating to the literal string `"DB_PASS"`).
const KNOWN_SECRET_SCHEMES: &[&str] = &[
    "infisical",
    "vault",
    "aws",
    "gcp",
    "azure",
    "kms",
    "secret",
    "secrets",
];

fn warn_if_unregistered_secret_scheme(name: &str, default: &str) {
    if KNOWN_SECRET_SCHEMES.contains(&name) {
        tracing::warn!(
            secret.prefix = name,
            "placeholder '${{{name}:{default}}}' fell back to a literal default because env var '{name}' \
             is unset and no SecretProvider is registered for prefix '{name}'. \
             Did you forget `.with_secret_provider(...)`?"
        );
    }
}

/// Scan raw config values to find which prefixes in `known_prefixes` are
/// actually referenced by at least one `${<prefix>:...}` placeholder (including
/// inside nested defaults, lists, and maps).
pub(crate) fn scan_referenced_prefixes(
    values: &HashMap<String, ConfigValue>,
    known_prefixes: &HashSet<String>,
) -> HashSet<String> {
    let mut found = HashSet::new();
    if known_prefixes.is_empty() {
        return found;
    }
    for val in values.values() {
        scan_value_prefixes(val, known_prefixes, &mut found);
    }
    found
}

fn scan_value_prefixes(
    val: &ConfigValue,
    known_prefixes: &HashSet<String>,
    found: &mut HashSet<String>,
) {
    match val {
        ConfigValue::String(s) if s.contains("${") => {
            scan_str_prefixes(s, known_prefixes, found);
        }
        ConfigValue::List(items) => {
            for item in items {
                scan_value_prefixes(item, known_prefixes, found);
            }
        }
        ConfigValue::Map(entries) => {
            for entry in entries.values() {
                scan_value_prefixes(entry, known_prefixes, found);
            }
        }
        _ => {}
    }
}

fn scan_str_prefixes(text: &str, known_prefixes: &HashSet<String>, found: &mut HashSet<String>) {
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let body = &rest[start + 2..];
        let Some(end) = closing_brace(body) else {
            return;
        };
        let reference = &body[..end];
        if let Some((head, tail)) = reference.split_once(':') {
            if known_prefixes.contains(head) {
                found.insert(head.to_string());
            }
            if tail.contains("${") {
                scan_str_prefixes(tail, known_prefixes, found);
            }
        }
        rest = &body[end + 1..];
    }
}

// ── Phase 2a: Bootstrap resolution (deferring registered prefixes) ──────────

/// Resolve bootstrap placeholders (`env:`, `file:`, plain `${VAR}` / `${VAR:default}`)
/// while leaving `${<prefix>:...}` placeholders for `deferred_prefixes` untouched.
///
/// When `best_effort` is `true` (used only for the Phase-1 preview inside
/// `load_config()`), unresolved bootstrap refs are left verbatim instead of
/// failing — Phase 2 runs with `best_effort = false` and fails fast.
pub(crate) fn resolve_bootstrap_values(
    values: &mut HashMap<String, ConfigValue>,
    deferred_prefixes: &HashSet<String>,
    best_effort: bool,
) -> Result<(), ConfigError> {
    let mut missing = Missing::default();
    for value in values.values_mut() {
        resolve_bootstrap_value(value, deferred_prefixes, best_effort, &mut missing)?;
    }
    if best_effort {
        Ok(())
    } else {
        missing.into_result()
    }
}

fn resolve_bootstrap_value(
    value: &mut ConfigValue,
    deferred_prefixes: &HashSet<String>,
    best_effort: bool,
    missing: &mut Missing,
) -> Result<(), ConfigError> {
    match value {
        ConfigValue::String(s) if s.contains("${") => {
            let mut renderer = BootstrapRenderer {
                deferred_prefixes,
                best_effort,
                stack: Vec::new(),
                missing,
                tainted: false,
                contains_deferred: false,
            };
            let rendered = renderer.render(s)?;
            // If a deferred `${<prefix>:...}` remains, keep as `String` so Phase 2c
            // can compile and taint it; if fully resolved and `file:` contributed,
            // taint immediately as `ConfigValue::Secret`.
            if !renderer.contains_deferred && renderer.tainted {
                *value = ConfigValue::Secret(SecretString::new(rendered));
            } else {
                *s = rendered;
            }
        }
        ConfigValue::List(items) => {
            for item in items {
                resolve_bootstrap_value(item, deferred_prefixes, best_effort, missing)?;
            }
        }
        ConfigValue::Map(entries) => {
            for entry in entries.values_mut() {
                resolve_bootstrap_value(entry, deferred_prefixes, best_effort, missing)?;
            }
        }
        _ => {}
    }
    Ok(())
}

struct BootstrapRenderer<'a> {
    deferred_prefixes: &'a HashSet<String>,
    best_effort: bool,
    stack: Vec<String>,
    missing: &'a mut Missing,
    tainted: bool,
    contains_deferred: bool,
}

impl BootstrapRenderer<'_> {
    fn render(&mut self, text: &str) -> Result<String, ConfigError> {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let body = &rest[start + 2..];
            let Some(end) = closing_brace(body) else {
                if self.best_effort {
                    out.push_str(&rest[start..]);
                    return Ok(out);
                }
                return Err(ConfigError::Load("Unclosed placeholder".into()));
            };
            let resolved = self.reference(&body[..end])?;
            out.push_str(&resolved);
            rest = &body[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    fn reference(&mut self, reference: &str) -> Result<String, ConfigError> {
        // Check if this placeholder targets a registered external secret provider.
        if let Some((head, _)) = reference.split_once(':')
            && self.deferred_prefixes.contains(head)
        {
            self.contains_deferred = true;
            return Ok(format!("${{{reference}}}"));
        }

        // Standard bootstrap lookup (`DefaultSecretResolver`: `file:`, `env:`, bare env var).
        if let Some(value) = self.lookup(reference)? {
            if reference.starts_with("file:") {
                self.tainted = true;
                // File secrets are opaque — never expand `${...}` inside them.
                return Ok(value);
            }
            return self.nested(reference, &value);
        }

        if !reference.starts_with("file:") {
            let from = if reference.starts_with("env:") { 4 } else { 0 };
            if let Some(colon) = reference[from..].find(':') {
                let (name, default) = (&reference[..from + colon], &reference[from + colon + 1..]);
                return match self.lookup(name)? {
                    Some(value) => self.nested(name, &value),
                    None => {
                        if !self.best_effort && from == 0 {
                            warn_if_unregistered_secret_scheme(name, default);
                        }
                        self.render(default)
                    }
                };
            }
        }

        if self.best_effort {
            Ok(format!("${{{reference}}}"))
        } else {
            self.missing.push(reference.trim().to_string());
            Ok(String::new())
        }
    }

    fn lookup(&self, reference: &str) -> Result<Option<String>, ConfigError> {
        match DefaultSecretResolver.resolve(reference) {
            Ok(value) => Ok(Some(value)),
            Err(ConfigError::NotFound(_)) => Ok(None),
            Err(e) if self.best_effort => {
                let _ = e;
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    fn nested(&mut self, reference: &str, value: &str) -> Result<String, ConfigError> {
        if !value.contains("${") {
            return Ok(value.to_string());
        }
        let name = reference.trim();
        if self.stack.iter().any(|seen| seen == name) || self.stack.len() >= MAX_DEPTH {
            let mut chain = self.stack.clone();
            chain.push(name.to_string());
            return Err(ConfigError::Load(format!(
                "Placeholder cycle {}",
                chain.join(" -> ")
            )));
        }
        self.stack.push(name.to_string());
        let rendered = self.render(value);
        self.stack.pop();
        rendered
    }
}

// ── Phase 2c: Compile templates & batch-resolve secrets asynchronously ──────

/// Compile all `${<prefix>:...}` placeholders across `values`, batch-resolve
/// them through `sources`, replace resolved entries with `ConfigValue::Secret`,
/// and return the compiled [`SecretGraphData`] for `LiveConfigRegistry`.
pub(crate) async fn resolve_secrets_async(
    values: &mut HashMap<String, ConfigValue>,
    sources: &HashMap<String, ConnectedSource>,
) -> Result<SecretGraphData, ConfigError> {
    let mut templates: HashMap<String, ValueTemplate> = HashMap::new();
    let mut missing = Missing::default();

    // 1. Walk every config value: resolve any newly-added bootstrap placeholders
    //    (e.g. strings injected by `ConfigProvider::load`) and compile any
    //    external secret placeholders into `ValueTemplate`s.
    let keys: Vec<String> = values.keys().cloned().collect();
    for key in keys {
        let val = values.get_mut(&key).expect("key exists");
        if let Some(tpl) = compile_value(val, sources, &mut missing)? {
            templates.insert(key, tpl);
        }
    }
    // Fail fast if a bootstrap placeholder inside a ConfigProvider value was missing.
    missing.into_result()?;

    // 2. Collect unique secret references grouped by provider prefix, and build
    //    the reverse index `SecretRef -> affected YAML keys`.
    let mut refs_by_prefix_set: HashMap<String, HashSet<String>> = HashMap::new();
    let mut dependents: HashMap<SecretRef, Vec<String>> = HashMap::new();
    for (key, tpl) in &templates {
        let mut refs = Vec::new();
        tpl.collect_refs(&mut refs);
        let mut seen_for_key = HashSet::new();
        for secret_ref in refs {
            refs_by_prefix_set
                .entry(secret_ref.prefix.clone())
                .or_default()
                .insert(secret_ref.name.clone());
            if seen_for_key.insert(secret_ref.clone()) {
                dependents
                    .entry(secret_ref)
                    .or_default()
                    .push(key.clone());
            }
        }
    }

    // Sort dependent key lists deterministically.
    for keys in dependents.values_mut() {
        keys.sort();
    }

    let mut references_by_prefix: HashMap<String, Vec<String>> = HashMap::new();
    for prefix in sources.keys() {
        let mut list: Vec<String> = refs_by_prefix_set
            .remove(prefix)
            .map(|set| set.into_iter().collect())
            .unwrap_or_default();
        list.sort();
        references_by_prefix.insert(prefix.clone(), list);
    }

    // 3. Batch-resolve secrets per provider prefix (one async round-trip per provider).
    let mut secret_entries: HashMap<SecretRef, SecretEntry> = HashMap::new();
    let mut sorted_prefixes: Vec<&String> = sources.keys().collect();
    sorted_prefixes.sort();
    for prefix in sorted_prefixes {
        let ref_names = references_by_prefix
            .get(prefix)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if ref_names.is_empty() {
            continue;
        }
        let connected = &sources[prefix];
        let borrowed: Vec<&str> = ref_names.iter().map(String::as_str).collect();
        let resolved_map = connected.source.resolve_batch(&borrowed).await?;
        for name in ref_names {
            let entry = SecretEntry {
                value: resolved_map.get(name).cloned(),
                last_error: None,
            };
            secret_entries.insert(SecretRef::new(prefix.clone(), name.clone()), entry);
        }
    }

    // 4. Render every compiled template into `values`, aggregating any missing
    //    required secret references into a single `ConfigError::NotFound`.
    let mut secret_missing = Missing::default();
    for (key, tpl) in &templates {
        let rendered = tpl.render_boot(&secret_entries, &mut secret_missing);
        values.insert(key.clone(), rendered);
    }
    secret_missing.into_result()?;

    let boot_sync = SystemTime::now();
    let last_sync_at = sources
        .keys()
        .map(|k| (k.clone(), boot_sync))
        .collect();

    Ok(SecretGraphData {
        secrets: secret_entries,
        dependents,
        templates,
        sources: sources
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(&v.source)))
            .collect(),
        references_by_prefix,
        last_sync_at,
        prefix_errors: HashMap::new(),
    })
}

fn compile_value(
    value: &mut ConfigValue,
    sources: &HashMap<String, ConnectedSource>,
    missing: &mut Missing,
) -> Result<Option<ValueTemplate>, ConfigError> {
    match value {
        ConfigValue::String(s) if s.contains("${") => {
            let mut compiler = TemplateCompiler {
                sources,
                stack: Vec::new(),
                missing,
                allow_external_sources: true,
            };
            let (tpl, has_secret_ref) = compiler.compile_string(s)?;
            if has_secret_ref {
                Ok(Some(ValueTemplate::String(tpl)))
            } else {
                // Only bootstrap placeholders were present (e.g. from ConfigProvider).
                let rendered = tpl
                    .parts
                    .into_iter()
                    .map(|p| match p {
                        TemplatePart::Literal(l) => l,
                        TemplatePart::Secret { .. } => unreachable!(),
                    })
                    .collect::<String>();
                if tpl.tainted_literal {
                    *value = ConfigValue::Secret(SecretString::new(rendered));
                } else {
                    *s = rendered;
                }
                Ok(None)
            }
        }
        ConfigValue::List(items) => {
            let mut compiled_items = Vec::with_capacity(items.len());
            let mut any_dynamic = false;
            for item in items.iter_mut() {
                if let Some(sub_tpl) = compile_value(item, sources, missing)? {
                    any_dynamic = true;
                    compiled_items.push(ItemTemplate::Dynamic(sub_tpl));
                } else {
                    compiled_items.push(ItemTemplate::Static(item.clone()));
                }
            }
            if any_dynamic {
                Ok(Some(ValueTemplate::List(compiled_items)))
            } else {
                Ok(None)
            }
        }
        ConfigValue::Map(entries) => {
            let mut compiled_entries = HashMap::with_capacity(entries.len());
            let mut any_dynamic = false;
            for (k, entry) in entries.iter_mut() {
                if let Some(sub_tpl) = compile_value(entry, sources, missing)? {
                    any_dynamic = true;
                    compiled_entries.insert(k.clone(), ItemTemplate::Dynamic(sub_tpl));
                } else {
                    compiled_entries.insert(k.clone(), ItemTemplate::Static(entry.clone()));
                }
            }
            if any_dynamic {
                Ok(Some(ValueTemplate::Map(compiled_entries)))
            } else {
                Ok(None)
            }
        }
        _ => Ok(None),
    }
}

struct TemplateCompiler<'a> {
    sources: &'a HashMap<String, ConnectedSource>,
    stack: Vec<String>,
    missing: &'a mut Missing,
    /// Disabled while recursively expanding an env-var value (`compile_nested`)
    /// so an environment variable containing `${infisical:OTHER}` can NEVER
    /// inject a new external secret reference (prevents template injection).
    allow_external_sources: bool,
}

impl TemplateCompiler<'_> {
    fn compile_string(&mut self, text: &str) -> Result<(StringTemplate, bool), ConfigError> {
        let mut parts: Vec<TemplatePart> = Vec::new();
        let mut tainted_literal = false;
        let mut has_secret_ref = false;
        let mut rest = text;

        while let Some(start) = rest.find("${") {
            if start > 0 {
                push_literal(&mut parts, &rest[..start]);
            }
            let body = &rest[start + 2..];
            let end = closing_brace(body)
                .ok_or_else(|| ConfigError::Load("Unclosed placeholder".into()))?;
            let (sub, sub_has_secret) = self.compile_reference(&body[..end])?;
            tainted_literal |= sub.tainted_literal;
            has_secret_ref |= sub_has_secret;
            for part in sub.parts {
                match part {
                    TemplatePart::Literal(l) => push_literal(&mut parts, &l),
                    other => parts.push(other),
                }
            }
            rest = &body[end + 1..];
        }
        if !rest.is_empty() {
            push_literal(&mut parts, rest);
        }

        Ok((
            StringTemplate {
                parts,
                tainted_literal,
            },
            has_secret_ref,
        ))
    }

    fn compile_reference(&mut self, reference: &str) -> Result<(StringTemplate, bool), ConfigError> {
        // 1. Registered external secret provider prefix (`<prefix>:<rest>`).
        //    Only allowed at top-level template syntax, NEVER inside an env var's
        //    expanded value (`allow_external_sources == false`).
        if let Some((head, rest)) = reference.split_once(':')
            && let Some(connected) = self.sources.get(head)
        {
            if !self.allow_external_sources {
                // Inside an expanded env-var value: never dispatch to external
                // secret sources and never misinterpret `<prefix>:<ref>` as a
                // `${VAR:default}` fallback — keep the text verbatim.
                return Ok((
                    StringTemplate {
                        parts: vec![TemplatePart::Literal(format!("${{{reference}}}"))],
                        tainted_literal: false,
                    },
                    false,
                ));
            }
            let (name, fallback) = if connected.supports_default {
                if let Some((n, def)) = rest.split_once(':') {
                    let (fb_tpl, _) = self.compile_string(def)?;
                    (n.trim().to_string(), Some(Box::new(fb_tpl)))
                } else {
                    (rest.trim().to_string(), None)
                }
            } else {
                (rest.trim().to_string(), None)
            };
            let part = TemplatePart::Secret {
                secret_ref: SecretRef::new(head.to_string(), name),
                fallback,
            };
            return Ok((
                StringTemplate {
                    parts: vec![part],
                    tainted_literal: false,
                },
                true,
            ));
        }

        // 2. Built-in bootstrap fallback (`file:`, `env:`, bare env var).
        if let Some(value) = self.lookup_bootstrap(reference)? {
            if reference.starts_with("file:") {
                return Ok((
                    StringTemplate {
                        parts: vec![TemplatePart::Literal(value)],
                        tainted_literal: true,
                    },
                    false,
                ));
            }
            return self.compile_nested(reference, &value);
        }

        if !reference.starts_with("file:") {
            let from = if reference.starts_with("env:") { 4 } else { 0 };
            if let Some(colon) = reference[from..].find(':') {
                let (name, default) = (&reference[..from + colon], &reference[from + colon + 1..]);
                return match self.lookup_bootstrap(name)? {
                    Some(value) => self.compile_nested(name, &value),
                    None => {
                        if from == 0 && !self.sources.contains_key(name) {
                            warn_if_unregistered_secret_scheme(name, default);
                        }
                        self.compile_string(default)
                    }
                };
            }
        }

        self.missing.push(reference.trim().to_string());
        Ok((
            StringTemplate {
                parts: Vec::new(),
                tainted_literal: false,
            },
            false,
        ))
    }

    fn lookup_bootstrap(&self, reference: &str) -> Result<Option<String>, ConfigError> {
        match DefaultSecretResolver.resolve(reference) {
            Ok(value) => Ok(Some(value)),
            Err(ConfigError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn compile_nested(
        &mut self,
        reference: &str,
        value: &str,
    ) -> Result<(StringTemplate, bool), ConfigError> {
        if !value.contains("${") {
            return Ok((
                StringTemplate {
                    parts: vec![TemplatePart::Literal(value.to_string())],
                    tainted_literal: false,
                },
                false,
            ));
        }
        let name = reference.trim();
        if self.stack.iter().any(|seen| seen == name) || self.stack.len() >= MAX_DEPTH {
            let mut chain = self.stack.clone();
            chain.push(name.to_string());
            return Err(ConfigError::Load(format!(
                "Placeholder cycle {}",
                chain.join(" -> ")
            )));
        }
        self.stack.push(name.to_string());
        let prev = self.allow_external_sources;
        self.allow_external_sources = false;
        let compiled = self.compile_string(value);
        self.allow_external_sources = prev;
        self.stack.pop();
        compiled
    }
}

fn push_literal(parts: &mut Vec<TemplatePart>, s: &str) {
    if let Some(TemplatePart::Literal(existing)) = parts.last_mut() {
        existing.push_str(s);
    } else {
        parts.push(TemplatePart::Literal(s.to_string()));
    }
}
