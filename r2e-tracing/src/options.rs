use tracing_subscriber::fmt::format::FmtSpan;

/// Log output format.
#[derive(serde::Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Pretty,
    Json,
}

/// Controls which span lifecycle events are recorded.
#[derive(serde::Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum SpanEvents {
    None,
    New,
    #[default]
    Close,
    Active,
    Full,
}

impl SpanEvents {
    /// Canonical lowercase label for this span-event mode.
    pub const fn as_str(&self) -> &'static str {
        match self {
            SpanEvents::None => "none",
            SpanEvents::New => "new",
            SpanEvents::Close => "close",
            SpanEvents::Active => "active",
            SpanEvents::Full => "full",
        }
    }

    /// Convert to the `tracing_subscriber` `FmtSpan` bitflag.
    pub fn to_fmt_span(&self) -> FmtSpan {
        match self {
            SpanEvents::None => FmtSpan::NONE,
            SpanEvents::New => FmtSpan::NEW,
            SpanEvents::Close => FmtSpan::CLOSE,
            SpanEvents::Active => FmtSpan::ACTIVE,
            SpanEvents::Full => FmtSpan::FULL,
        }
    }
}

/// Shape of the [`LogFormat::Json`] lines.
///
/// With `flatten` unset (the default) the JSON format is `tracing-subscriber`'s
/// own: the message and the event fields nested under `"fields"`. With
/// `flatten` set, the console layer writes one flat object per event instead —
/// event fields at the top level, the message under `message_key`, the
/// current span under `"span"` and the span stack under `"spans"` — the shape
/// log stores such as VictoriaLogs or Loki index without a parsing pipeline.
///
/// Bound to the YAML `tracing.json` section by `r2e-core` (`JsonLogConfig`).
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub struct JsonOptions {
    /// Write flat lines (event fields at the top level). Default `false`.
    pub flatten: bool,
    /// Key of the event message in a flat line. Default `"message"`
    /// (VictoriaLogs expects `"_msg"`). An event without a message gets its
    /// target there.
    pub message_key: String,
    /// Add the current span (`"span": {"name": .., <fields>}`) to flat lines.
    /// Default `true`.
    pub current_span: bool,
    /// Add the span stack, root first (`"spans": [..]`), to flat lines.
    /// Default `true`.
    pub span_list: bool,
}

impl Default for JsonOptions {
    fn default() -> Self {
        Self {
            flatten: false,
            message_key: "message".to_owned(),
            current_span: true,
            span_list: true,
        }
    }
}

impl JsonOptions {
    pub fn with_flatten(mut self, flatten: bool) -> Self {
        self.flatten = flatten;
        self
    }

    pub fn with_message_key(mut self, message_key: impl Into<String>) -> Self {
        self.message_key = message_key.into();
        self
    }

    pub fn with_current_span(mut self, current_span: bool) -> Self {
        self.current_span = current_span;
        self
    }

    pub fn with_span_list(mut self, span_list: bool) -> Self {
        self.span_list = span_list;
        self
    }
}

/// The knobs of the subscriber [`install`](crate::install) builds.
///
/// All fields except `filter` and `json` are `Option` — `None` means "use the subscriber
/// default". `filter` is an `EnvFilter` directive string; the `RUST_LOG`
/// environment variable takes priority over it. [`Default`] gives the filter
/// `"info"`, nested JSON and every other knob unset.
///
/// `r2e-core`'s `TracingConfig` is the YAML-bound twin of this struct
/// (`tracing:` section) and converts both ways.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub struct TracingOptions {
    /// `EnvFilter` directive string. `RUST_LOG` env var takes priority.
    pub filter: String,
    /// Log format: `pretty` (default) or `json`.
    pub format: Option<LogFormat>,
    /// Print the target (module path) in each log line.
    pub target: Option<bool>,
    /// Print thread IDs.
    pub thread_ids: Option<bool>,
    /// Print thread names.
    pub thread_names: Option<bool>,
    /// Print file name where the log originated.
    pub file: Option<bool>,
    /// Print line number where the log originated.
    pub line_number: Option<bool>,
    /// Print the log level.
    pub level: Option<bool>,
    /// Enable ANSI color codes in output.
    pub ansi: Option<bool>,
    /// Which span lifecycle events to record.
    pub span_events: Option<SpanEvents>,
    /// Shape of the JSON lines (flat or nested); ignored by `pretty`.
    pub json: JsonOptions,
    /// Add R2E's console layer to the stack. Default `true`; `false` leaves
    /// the output to the contributed layers (a custom console).
    pub console: bool,
}

impl Default for TracingOptions {
    fn default() -> Self {
        Self::new("info")
    }
}

impl TracingOptions {
    /// Options with this `EnvFilter` directive and every other knob unset.
    pub fn new(filter: impl Into<String>) -> Self {
        Self {
            filter: filter.into(),
            format: None,
            target: None,
            thread_ids: None,
            thread_names: None,
            file: None,
            line_number: None,
            level: None,
            ansi: None,
            span_events: None,
            json: JsonOptions::default(),
            console: true,
        }
    }

    pub fn with_format(mut self, format: LogFormat) -> Self {
        self.format = Some(format);
        self
    }

    pub fn with_filter(mut self, filter: impl Into<String>) -> Self {
        self.filter = filter.into();
        self
    }

    pub fn with_target(mut self, target: bool) -> Self {
        self.target = Some(target);
        self
    }

    pub fn with_thread_ids(mut self, thread_ids: bool) -> Self {
        self.thread_ids = Some(thread_ids);
        self
    }

    pub fn with_thread_names(mut self, thread_names: bool) -> Self {
        self.thread_names = Some(thread_names);
        self
    }

    pub fn with_file(mut self, file: bool) -> Self {
        self.file = Some(file);
        self
    }

    pub fn with_line_number(mut self, line_number: bool) -> Self {
        self.line_number = Some(line_number);
        self
    }

    pub fn with_level(mut self, level: bool) -> Self {
        self.level = Some(level);
        self
    }

    pub fn with_ansi(mut self, ansi: bool) -> Self {
        self.ansi = Some(ansi);
        self
    }

    pub fn with_span_events(mut self, span_events: SpanEvents) -> Self {
        self.span_events = Some(span_events);
        self
    }

    pub fn with_json(mut self, json: JsonOptions) -> Self {
        self.json = json;
        self
    }

    pub fn with_console(mut self, console: bool) -> Self {
        self.console = console;
        self
    }

    /// Resolve the effective format, defaulting to `Pretty`.
    pub fn effective_format(&self) -> LogFormat {
        self.format.clone().unwrap_or_default()
    }

    /// Resolve the effective `FmtSpan`, defaulting to `CLOSE`.
    pub fn effective_span_events(&self) -> FmtSpan {
        self.span_events
            .as_ref()
            .map(SpanEvents::to_fmt_span)
            .unwrap_or(FmtSpan::CLOSE)
    }
}
