//! `moth-bridge` — the heart of Moth: intercept the Phoenix guest↔host bridge
//! and run every frame through a chain of sinks.
//!
//! On iOS the guest and host talk through two function-pointer slots in two
//! vtables inside `PhoenixFatClient`: a `dispatch` slot (host→guest) and a
//! `call` slot (guest→host). Moth locates both by signature (`moth-sigscan`)
//! and swaps them before the guest exists, saving the originals and forwarding
//! to them, so it observes the first frame in each direction.
//!
//! The split that keeps this testable: the **orchestration** (classify a frame,
//! run it through the sink chain, decide pass/replace/drop) lives in plain,
//! host-testable Rust here. The **iOS glue** (reading/swapping the raw vtable
//! slots and marshalling C pointers) is a thin, `unsafe`, device-only layer in
//! [`ios`], behind the off-by-default `ios-bridge` feature; it just calls
//! [`process`]. See `docs/m2-bridge-bringup.md`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};

use moth_wire::{Direction, Frame, FrameKind};

/// What a sink decides for a frame.
pub enum Action {
    /// Leave the frame unchanged.
    Pass,
    /// Replace the frame bytes with these.
    Replace(Vec<u8>),
    /// Drop the frame entirely.
    Drop,
}

/// A policy applied to frames crossing the bridge. Plugins never implement this
/// directly; the runtime translates typed plugin intents into sinks.
pub trait Sink: Send {
    fn name(&self) -> &str;
    fn on_frame(&mut self, frame: &Frame) -> Action;
}

/// Ordered chain of sinks. `run` threads a frame through each in turn.
#[derive(Default)]
pub struct SinkChain {
    sinks: Vec<Box<dyn Sink>>,
}

impl SinkChain {
    #[must_use]
    pub fn new() -> Self {
        Self { sinks: Vec::new() }
    }

    pub fn install(&mut self, sink: Box<dyn Sink>) {
        self.sinks.push(sink);
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.sinks.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sinks.is_empty()
    }

    /// Run `frame` through the chain. Returns `None` if a sink dropped it, or
    /// the final (possibly rewritten) frame. A panicking sink is isolated: the
    /// frame passes through it unmodified.
    #[must_use]
    pub fn run(&mut self, frame: Frame) -> Option<Frame> {
        let mut current = frame;
        for sink in &mut self.sinks {
            let direction = current.direction;
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink.on_frame(&current)));
            match result {
                Ok(Action::Pass) => {}
                Ok(Action::Replace(bytes)) => current = Frame { direction, bytes },
                Ok(Action::Drop) => return None,
                Err(_) => {
                    log::warn!("sink {:?} panicked; passing frame unmodified", sink.name());
                }
            }
        }
        Some(current)
    }
}

/// A sink that logs every frame and passes it unchanged. The first thing to
/// install at M2 bring-up: it turns the bridge into a live trace of what the
/// guest and host say to each other.
pub struct FrameLogger {
    /// How many leading bytes of the frame to hex-dump.
    pub preview: usize,
}

impl Default for FrameLogger {
    fn default() -> Self {
        Self { preview: 32 }
    }
}

impl Sink for FrameLogger {
    fn name(&self) -> &str {
        "frame-logger"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        let n = frame.bytes.len().min(self.preview);
        let hex: String = frame.bytes[..n]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        let more = if frame.bytes.len() > n { " …" } else { "" };
        log::info!(
            "bridge {:?} {:?} len={} [{hex}{more}]",
            frame.direction,
            frame.kind(),
            frame.bytes.len(),
        );
        Action::Pass
    }
}

/// Process-wide sink chain. The iOS trampolines and any host harness push
/// frames through this.
fn chain() -> &'static Mutex<SinkChain> {
    static CHAIN: OnceLock<Mutex<SinkChain>> = OnceLock::new();
    CHAIN.get_or_init(|| Mutex::new(SinkChain::new()))
}

/// Install a sink into the process-wide chain (call order = run order).
pub fn install_sink(sink: Box<dyn Sink>) {
    if let Ok(mut c) = chain().lock() {
        c.install(sink);
    }
}

/// How many sinks are installed process-wide.
#[must_use]
pub fn installed_sinks() -> usize {
    chain().lock().map(|c| c.len()).unwrap_or(0)
}

/// Run one raw frame (given its direction and bytes) through the process-wide
/// chain. Returns the bytes to forward, or `None` if the frame was dropped.
/// This is the single seam the iOS trampolines call; keeping it here means the
/// whole decision path is unit-tested on the host.
#[must_use]
pub fn process(direction: Direction, bytes: Vec<u8>) -> Option<Vec<u8>> {
    let frame = Frame { direction, bytes };
    match chain().lock() {
        Ok(mut c) => c.run(frame).map(|f| f.bytes),
        Err(_) => Some(frame.bytes), // poisoned: fail open, never swallow traffic
    }
}

/// A bounded, shareable ring of recent log lines — the capture buffer an
/// on-device viewer reads (e.g. served over localhost to Safari, or written to
/// the app's Documents so it shows in the Files app). Needed because a jailed
/// iPhone with no computer has no easy way to read os_log.
#[derive(Clone)]
pub struct RingLog {
    inner: Arc<Mutex<VecDeque<String>>>,
    cap: usize,
}

impl RingLog {
    #[must_use]
    pub fn new(cap: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(cap.min(1024)))),
            cap: cap.max(1),
        }
    }

    pub fn push(&self, line: impl Into<String>) {
        if let Ok(mut q) = self.inner.lock() {
            while q.len() >= self.cap {
                q.pop_front();
            }
            q.push_back(line.into());
        }
    }

    /// Oldest-to-newest copy of the current contents.
    #[must_use]
    pub fn snapshot(&self) -> Vec<String> {
        self.inner
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.lock().map(|q| q.len()).unwrap_or(0)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A sink that records a one-line summary of each frame into a [`RingLog`] and
/// passes the frame unchanged. Pair with an on-device viewer during bring-up.
pub struct BufferSink {
    log: RingLog,
    preview: usize,
}

impl BufferSink {
    #[must_use]
    pub fn new(log: RingLog) -> Self {
        Self { log, preview: 32 }
    }
}

impl Sink for BufferSink {
    fn name(&self) -> &str {
        "buffer"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        // Decoded envelope fields when the header parses; falls back to the
        // raw hex preview for anything we don't recognise.
        let meta = match frame.header() {
            Some(h) => {
                let op = h
                    .opcode
                    .map_or_else(|| "-".to_string(), |o| format!("{o:#04x}"));
                let seq = h.seq.map_or_else(|| "-".to_string(), |s| format!("{s:#x}"));
                // Prefer the structured object decode; fall back to raw string
                // tokens when the payload isn't a (decodable) object.
                let body = match moth_wire::tlv::decode_object(frame.payload()) {
                    Some(obj) => format!(" obj={}", obj.summary()),
                    None => {
                        let toks = moth_wire::printable_tokens(frame.payload(), 3);
                        if toks.is_empty() {
                            String::new()
                        } else {
                            format!(" tokens={toks:?}")
                        }
                    }
                };
                format!("op={op} seq={seq} plen={}{body}", h.declared_len)
            }
            None => {
                let n = frame.bytes.len().min(self.preview);
                let hex: String = frame.bytes[..n]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                format!("[{hex}]")
            }
        };
        self.log.push(format!(
            "{:?} {:?} len={} {meta}",
            frame.direction,
            frame.kind(),
            frame.bytes.len()
        ));
        Action::Pass
    }
}

/// The first *matching* sink: watches one channel `opcode` (optionally scoped
/// to one `direction`) and logs each matching frame's decoded header and string
/// tokens, passing it through unchanged. It proves typed matching end-to-end on
/// the live bridge without altering traffic — the safe precursor to a sink that
/// rewrites or drops a matched method.
pub struct MethodTap {
    log: RingLog,
    opcode: u16,
    direction: Option<Direction>,
}

impl MethodTap {
    #[must_use]
    pub fn new(log: RingLog, opcode: u16) -> Self {
        Self {
            log,
            opcode,
            direction: None,
        }
    }

    /// Scope the tap to a single direction.
    #[must_use]
    pub fn on(mut self, direction: Direction) -> Self {
        self.direction = Some(direction);
        self
    }

    /// Does this frame match the tap's direction + opcode filter?
    #[must_use]
    pub fn matches(&self, frame: &Frame) -> bool {
        if self.direction.is_some_and(|d| d != frame.direction) {
            return false;
        }
        frame.header().and_then(|h| h.opcode) == Some(self.opcode)
    }
}

impl Sink for MethodTap {
    fn name(&self) -> &str {
        "method-tap"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        if self.matches(frame) {
            let toks = moth_wire::printable_tokens(frame.payload(), 3);
            let seq = frame
                .header()
                .and_then(|h| h.seq)
                .map_or_else(|| "-".to_string(), |s| format!("{s:#x}"));
            self.log.push(format!(
                "tap op={:#04x} {:?} seq={seq} tokens={toks:?}",
                self.opcode, frame.direction,
            ));
        }
        Action::Pass
    }
}

/// Capture tap: logs the **full payload hex** (up to `max` bytes) of selected
/// host-call frames, so still-unproven TLV type tags can be decoded from
/// complete bytes rather than a preview. Scope it to one `opcode`, or pass
/// `None` to auto-capture the *next grammar gap* — any object that decodes only
/// partially (`truncated`), on whatever channel. Each line reports where
/// [`moth_wire::tlv::decode_object`] stopped. Observe-only.
pub struct RawTap {
    log: RingLog,
    opcode: Option<u16>,
    max: usize,
}

impl RawTap {
    /// Capture one specific opcode.
    #[must_use]
    pub fn new(log: RingLog, opcode: u16, max: usize) -> Self {
        Self {
            log,
            opcode: Some(opcode),
            max,
        }
    }

    /// Capture any host-call frame whose payload decodes only partially — i.e.
    /// the next unproven tag, wherever it turns up.
    #[must_use]
    pub fn truncated_only(log: RingLog, max: usize) -> Self {
        Self {
            log,
            opcode: None,
            max,
        }
    }
}

impl Sink for RawTap {
    fn name(&self) -> &str {
        "raw-tap"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        let Some(h) = frame.header() else {
            return Action::Pass; // UI-op batch or unknown envelope — skip
        };
        let p = frame.payload();
        let decoded = moth_wire::tlv::decode_object(p);
        let capture = match self.opcode {
            Some(op) => h.opcode == Some(op),
            // Gap-capture mode: frames we could not fully decode, or that carry
            // an undecoded trailing blob after their fields.
            None => decoded
                .as_ref()
                .is_some_and(|o| o.truncated || o.trailing > 0),
        };
        if capture {
            let n = p.len().min(self.max);
            let hex: String = p[..n]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ");
            let state = decoded.map_or_else(
                || "none".to_string(),
                |o| format!("{}f t={} +{}b", o.fields.len(), o.truncated, o.trailing),
            );
            let op = h
                .opcode
                .map_or_else(|| "-".to_string(), |o| format!("{o:#04x}"));
            self.log.push(format!(
                "raw op={op} plen={} decoded={state} [{hex}{}]",
                p.len(),
                if p.len() > n { " …" } else { "" },
            ));
        }
        Action::Pass
    }
}

/// First *action* sink (M4, step 1): for one `opcode`, decode the payload
/// object, re-encode it **unchanged**, splice back any trailing blob, and
/// `Replace` the frame with the rebuilt bytes. Because the encoder is
/// byte-exact, the rebuilt frame equals the original — this changes nothing,
/// but it proves the decode → encode → `Replace` path end-to-end on the live
/// bridge, the safe precursor to a sink that actually edits a field. If the
/// payload does not fully decode, or the rebuild is not byte-identical (an
/// encoder bug), it logs and passes the frame through untouched — it never
/// emits bytes it is not certain reproduce the original.
pub struct RoundtripRewrite {
    log: RingLog,
    opcode: u16,
}

impl RoundtripRewrite {
    #[must_use]
    pub fn new(log: RingLog, opcode: u16) -> Self {
        Self { log, opcode }
    }

    /// Rebuild the full frame by re-encoding its payload object. Returns the
    /// rebuilt bytes, or `None` if the frame should be passed through untouched
    /// (wrong opcode, no header, or a payload we can't fully round-trip).
    #[must_use]
    pub fn rebuild(&self, frame: &Frame) -> Option<Vec<u8>> {
        let h = frame.header()?;
        if h.opcode != Some(self.opcode) {
            return None;
        }
        let payload = frame.payload();
        let obj = moth_wire::tlv::decode_object(payload)?;
        if obj.truncated {
            return None; // only rewrite what we fully understand
        }
        let mut new_payload = moth_wire::tlv::encode_object(&obj.fields);
        // Splice the trailing blob (bytes after the object) back unchanged.
        if new_payload.len() <= payload.len() {
            new_payload.extend_from_slice(&payload[new_payload.len()..]);
        }
        let mut out = frame.bytes[..h.header_len].to_vec();
        out.extend_from_slice(&new_payload);
        Some(out)
    }
}

impl Sink for RoundtripRewrite {
    fn name(&self) -> &str {
        "roundtrip"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        let Some(out) = self.rebuild(frame) else {
            return Action::Pass;
        };
        let exact = out == frame.bytes;
        let seq = frame
            .header()
            .and_then(|h| h.seq)
            .map_or_else(|| "-".to_string(), |s| format!("{s:#x}"));
        self.log.push(format!(
            "roundtrip op={:#04x} seq={seq} len={} exact={exact}",
            self.opcode,
            out.len()
        ));
        // Safety: in this behaviour-preserving mode, only replace when the
        // rebuild is byte-identical; otherwise pass the original through.
        if exact {
            Action::Replace(out)
        } else {
            Action::Pass
        }
    }
}

/// First behaviour-changing sink (M4, step 2): drop a specific call. Matches a
/// frame by `opcode` **and** a byte `needle` anywhere in its payload (e.g. a URL
/// fragment), and returns [`Action::Drop`] for it — the real host-call is never
/// made, and the trampoline hands the guest an empty answer (`Answer::empty`).
/// Every other frame passes untouched.
///
/// Scope it tightly: the needle makes it drop exactly the one call you mean
/// (e.g. the `/science` analytics POST), not a whole channel.
pub struct DropMatch {
    log: RingLog,
    opcode: u16,
    needle: Vec<u8>,
    label: &'static str,
}

impl DropMatch {
    #[must_use]
    pub fn new(log: RingLog, opcode: u16, needle: &str, label: &'static str) -> Self {
        Self {
            log,
            opcode,
            needle: needle.as_bytes().to_vec(),
            label,
        }
    }

    /// Does this frame match the opcode and contain the needle in its payload?
    #[must_use]
    pub fn matches(&self, frame: &Frame) -> bool {
        let Some(h) = frame.header() else {
            return false;
        };
        if h.opcode != Some(self.opcode) {
            return false;
        }
        contains(frame.payload(), &self.needle)
    }
}

/// Byte-substring search (small needles, so the naive scan is fine).
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return needle.is_empty();
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

impl Sink for DropMatch {
    fn name(&self) -> &str {
        "drop-match"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        if self.matches(frame) {
            let seq = frame
                .header()
                .and_then(|h| h.seq)
                .map_or_else(|| "-".to_string(), |s| format!("{s:#x}"));
            self.log.push(format!(
                "DROP op={:#04x} seq={seq} len={} ({})",
                self.opcode,
                frame.bytes.len(),
                self.label
            ));
            Action::Drop
        } else {
            Action::Pass
        }
    }
}

/// Capture tap for UI-op batch frames (the `00 00 00 00`-marked view-tree
/// frames, [`FrameKind::UiOpBatch`]). Logs the full payload hex (up to
/// `max_bytes`) of the first `budget` batches, so the UI-op vocabulary can be
/// reverse-engineered from complete bytes (`moth-ui`'s batch decoder). Raw
/// capture only — no decode dependency, observe-only.
pub struct BatchTap {
    log: RingLog,
    max_bytes: usize,
    budget: usize,
}

impl BatchTap {
    #[must_use]
    pub fn new(log: RingLog, max_bytes: usize, budget: usize) -> Self {
        Self {
            log,
            max_bytes,
            budget,
        }
    }
}

impl Sink for BatchTap {
    fn name(&self) -> &str {
        "batch-tap"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        if self.budget > 0 && frame.kind() == FrameKind::UiOpBatch {
            self.budget -= 1;
            let n = frame.bytes.len().min(self.max_bytes);
            let hex: String = frame.bytes[..n]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ");
            self.log.push(format!(
                "batch len={} [{hex}{}]",
                frame.bytes.len(),
                if frame.bytes.len() > n { " …" } else { "" },
            ));
        }
        Action::Pass
    }
}

/// Batch analog of [`RoundtripRewrite`] (M5): decode a UI-op batch, re-encode it
/// **unchanged**, and `Replace` the frame with the rebuilt bytes. Byte-exact
/// when the batch fully decodes, so the live UI is unaffected — it proves the
/// batch encoder is faithful on real view traffic, the safe precursor to Moth
/// emitting its own UI. It replaces only on an exact, fully-decoded rebuild and
/// otherwise passes the frame through; a mismatch (an encoder gap) is logged.
pub struct BatchRoundtrip {
    log: RingLog,
    exact: u32,
    mismatch: u32,
}

impl BatchRoundtrip {
    #[must_use]
    pub fn new(log: RingLog) -> Self {
        Self {
            log,
            exact: 0,
            mismatch: 0,
        }
    }
}

impl Sink for BatchRoundtrip {
    fn name(&self) -> &str {
        "batch-roundtrip"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        if frame.kind() != FrameKind::UiOpBatch {
            return Action::Pass;
        }
        let Some(batch) = moth_ui::batch::decode_batch(&frame.bytes) else {
            return Action::Pass;
        };
        if batch.truncated {
            return Action::Pass; // contains an op we can't yet rebuild
        }
        let out = moth_ui::batch::encode_batch(&batch);
        if out == frame.bytes {
            self.exact += 1;
            if self.exact == 1 || self.exact % 16 == 0 {
                self.log.push(format!(
                    "batch-rt ok x{} (last {} ops)",
                    self.exact,
                    batch.ops.len()
                ));
            }
            Action::Replace(out)
        } else {
            self.mismatch += 1;
            self.log.push(format!(
                "batch-rt MISMATCH #{} ops={} len {}->{}",
                self.mismatch,
                batch.ops.len(),
                frame.bytes.len(),
                out.len()
            ));
            Action::Pass
        }
    }
}

/// Node property key observed to carry a background color (`i64`, packed ARGB).
const PROP_BG_COLOR: u16 = 90;

/// Moth tint, ARGB `0xff8a2be2` (blueviolet).
const MOTH_TINT: i64 = 0xff8a_2be2;

/// Is `v` an ARGB color value (opaque alpha, no high bits) rather than some
/// other `i64`? Guards the recolor so only real colors are touched.
fn looks_like_color(v: i64) -> bool {
    let u = v as u64;
    (u >> 32) == 0 && ((u >> 24) & 0xff) == 0xff
}

fn recolor_props(props: &mut [(u16, moth_wire::tlv::Tlv)], changed: &mut u32) {
    for (key, val) in props.iter_mut() {
        if *key == PROP_BG_COLOR {
            if let moth_wire::tlv::Tlv::I64(c) = val {
                if looks_like_color(*c) {
                    *val = moth_wire::tlv::Tlv::I64(MOTH_TINT);
                    *changed += 1;
                }
            }
        }
    }
}

/// The first Moth-drawn change (M5): recolor background-color props to the Moth
/// tint through the UI-op encoder. Decodes each UI-op batch, rewrites matching
/// `i64` colors (key 90) to [`MOTH_TINT`], re-encodes and `Replace`s. Only a
/// fixed-size color value changes, so the batch stays structurally valid; the
/// effect is a visible, reversible tint — proof Moth draws via the view path.
pub struct TintSink {
    log: RingLog,
    total: u32,
}

impl TintSink {
    #[must_use]
    pub fn new(log: RingLog) -> Self {
        Self { log, total: 0 }
    }
}

impl Sink for TintSink {
    fn name(&self) -> &str {
        "tint"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        if frame.kind() != FrameKind::UiOpBatch {
            return Action::Pass;
        }
        let Some(mut batch) = moth_ui::batch::decode_batch(&frame.bytes) else {
            return Action::Pass;
        };
        if batch.truncated {
            return Action::Pass; // don't rewrite a batch we can't fully rebuild
        }
        let mut changed = 0u32;
        for op in &mut batch.ops {
            match op {
                moth_ui::batch::Op::CreateNode { props, .. }
                | moth_ui::batch::Op::SetNode { props, .. } => recolor_props(props, &mut changed),
                moth_ui::batch::Op::SetNodeObject {
                    value: moth_wire::tlv::Tlv::Object(fields),
                    ..
                } => recolor_props(fields, &mut changed),
                _ => {}
            }
        }
        if changed == 0 {
            return Action::Pass;
        }
        let out = moth_ui::batch::encode_batch(&batch);
        self.total += changed;
        self.log
            .push(format!("tint: recolored {changed} (total {})", self.total));
        Action::Replace(out)
    }
}

/// Apply colour **remaps** to UI-op batches (M7 themes): wherever a prop's `i64`
/// colour value matches a remap's `from` (packed ARGB), rewrite it to `to`. Any
/// colour prop is covered (not just key 90), but only values explicitly listed
/// in the theme are touched, so it is opt-in and safe. Re-encodes byte-exact via
/// `moth-ui`. This is the applied form of a theme — the colour map comes from a
/// theme on disk; `TintSink` is the one-colour demo this generalises.
pub struct ThemeSink {
    log: RingLog,
    /// `from` ARGB -> `to` ARGB.
    remaps: std::collections::HashMap<u32, u32>,
    total: u32,
}

impl ThemeSink {
    #[must_use]
    pub fn new(log: RingLog, remaps: &[(u32, u32)]) -> Self {
        Self {
            log,
            remaps: remaps.iter().copied().collect(),
            total: 0,
        }
    }

    fn remap_props(&self, props: &mut [(u16, moth_wire::tlv::Tlv)], changed: &mut u32) {
        for (_key, val) in props.iter_mut() {
            if let moth_wire::tlv::Tlv::I64(c) = val {
                // Only the low 32 bits carry the ARGB colour.
                if let Ok(argb) = u32::try_from(*c as u64 & 0xFFFF_FFFF) {
                    if let Some(&to) = self.remaps.get(&argb) {
                        *val = moth_wire::tlv::Tlv::I64(i64::from(to));
                        *changed += 1;
                    }
                }
            }
        }
    }
}

impl Sink for ThemeSink {
    fn name(&self) -> &str {
        "theme"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        if self.remaps.is_empty() || frame.kind() != FrameKind::UiOpBatch {
            return Action::Pass;
        }
        let Some(mut batch) = moth_ui::batch::decode_batch(&frame.bytes) else {
            return Action::Pass;
        };
        if batch.truncated {
            return Action::Pass;
        }
        let mut changed = 0u32;
        for op in &mut batch.ops {
            match op {
                moth_ui::batch::Op::CreateNode { props, .. }
                | moth_ui::batch::Op::SetNode { props, .. } => {
                    self.remap_props(props, &mut changed)
                }
                moth_ui::batch::Op::SetNodeObject {
                    value: moth_wire::tlv::Tlv::Object(fields),
                    ..
                } => self.remap_props(fields, &mut changed),
                _ => {}
            }
        }
        if changed == 0 {
            return Action::Pass;
        }
        let out = moth_ui::batch::encode_batch(&batch);
        self.total += changed;
        self.log
            .push(format!("theme: remapped {changed} (total {})", self.total));
        Action::Replace(out)
    }
}

/// Recon for the native plugin toggle (M5): a Settings toggle tap persists via a
/// REST `PATCH /users/@me/settings-proto/<n>` (op `0x2b`) whose **tiny body is
/// the proto delta for just the changed field** — not the 16 KB full sync (op
/// `0x16`). This logs that body (hex + ASCII) for any settings-proto PATCH, so
/// one capture (toggle a switch off→on→off) reveals the field and its
/// true/false values — enough to pin which setting a hijacked row drives.
/// Observe-only, budget-bound.
pub struct SettingsPatchProbe {
    log: RingLog,
    budget: usize,
}

impl SettingsPatchProbe {
    #[must_use]
    pub fn new(log: RingLog, budget: usize) -> Self {
        Self { log, budget }
    }
}

/// True if `needle` occurs anywhere in `hay`.
fn contains_bytes(hay: &[u8], needle: &[u8]) -> bool {
    needle.len() <= hay.len() && hay.windows(needle.len()).any(|w| w == needle)
}

impl Sink for SettingsPatchProbe {
    fn name(&self) -> &str {
        "settings-patch"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        if self.budget == 0 || frame.header().and_then(|h| h.opcode) != Some(0x2b) {
            return Action::Pass;
        }
        let Some(header) = frame.header() else {
            return Action::Pass;
        };
        let payload = frame.payload();
        if !contains_bytes(payload, b"/settings-proto/") {
            return Action::Pass;
        }
        // The request body is the trailing bytes past the declared descriptor
        // object — a small proto delta for a single setting change.
        let body = payload.get(header.declared_len as usize..).unwrap_or(&[]);
        if body.is_empty() {
            return Action::Pass;
        }
        let ascii: String = body
            .iter()
            .take(64)
            .map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        let hex: String = body
            .iter()
            .take(64)
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join("");
        self.log.push(format!(
            "settings-patch: body {}b :: {ascii} | {hex}",
            body.len()
        ));
        self.budget -= 1;
        Action::Pass
    }
}

/// Make a hijacked Settings toggle drive Moth's plugin kill-switch (M5). A
/// boolean toggle persists via `PATCH /users/@me/settings-proto/<n>` (op `0x2b`)
/// with a tiny proto-delta body; this matches the *specific* relabeled toggle by
/// the pinned body signature for its on and off states (captured with
/// [`SettingsPatchProbe`]) and calls `set_enabled` to flip the kill-switch. The
/// frame still passes, so the hijacked setting also flips — pick an innocuous one
/// to relabel.
///
/// **Inert until pinned**: with both signatures empty it never fires, so it can
/// never act on a guessed or unrelated setting. The matched state (on/off) comes
/// from which signature matches, not from parsing the proto.
pub struct PluginToggleSink {
    log: RingLog,
    on_sig: Vec<u8>,
    off_sig: Vec<u8>,
    set_enabled: Box<dyn Fn(bool) + Send>,
}

impl PluginToggleSink {
    #[must_use]
    pub fn new(
        log: RingLog,
        on_sig: Vec<u8>,
        off_sig: Vec<u8>,
        set_enabled: Box<dyn Fn(bool) + Send>,
    ) -> Self {
        Self {
            log,
            on_sig,
            off_sig,
            set_enabled,
        }
    }

    fn inert(&self) -> bool {
        self.on_sig.is_empty() && self.off_sig.is_empty()
    }
}

impl Sink for PluginToggleSink {
    fn name(&self) -> &str {
        "plugin-toggle"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        if self.inert() || frame.header().and_then(|h| h.opcode) != Some(0x2b) {
            return Action::Pass;
        }
        let Some(header) = frame.header() else {
            return Action::Pass;
        };
        let payload = frame.payload();
        if !contains_bytes(payload, b"/settings-proto/") {
            return Action::Pass;
        }
        let body = payload.get(header.declared_len as usize..).unwrap_or(&[]);
        let enabled = if !self.on_sig.is_empty() && contains_bytes(body, &self.on_sig) {
            Some(true)
        } else if !self.off_sig.is_empty() && contains_bytes(body, &self.off_sig) {
            Some(false)
        } else {
            None
        };
        if let Some(enabled) = enabled {
            (self.set_enabled)(enabled);
            self.log.push(format!(
                "plugin-toggle: plugins {}",
                if enabled { "enabled" } else { "disabled" }
            ));
        }
        Action::Pass
    }
}

/// Node property key observed to carry a node's visible text value (e.g.
/// `"All good"`, `"Block"`). Phoenix has no `text` node kind — text is a string
/// prop on a `view`.
const PROP_TEXT: u16 = 499;

/// Read-only native Moth surface (M5): relabel one existing settings row's
/// visible text to a live Moth status line, reusing the proven node-modify path
/// (like [`TintSink`], but on a string prop). It matches a pinned `anchor`
/// string on [`PROP_TEXT`] and rewrites that value to `replacement`; the batch
/// is re-encoded byte-exact by `moth-ui`, which recomputes every length, so a
/// text of any size is safe. No nodes are created and no taps are handled — this
/// draws Moth into settings read-only. Tap handling (making it a real toggle) is
/// a later step once the guest-side event channel is mapped.
///
/// `anchor` is pinned from an on-device capture (the probe's `ui: set … 499=…`
/// lines); it is matched exactly, and `replacement` never equals it, so the
/// rewrite is idempotent within a batch and reapplies cleanly on each redraw.
pub struct SettingsLabelSink {
    log: RingLog,
    anchor: String,
    replacement: String,
    total: u32,
}

impl SettingsLabelSink {
    #[must_use]
    pub fn new(log: RingLog, anchor: String, replacement: String) -> Self {
        Self {
            log,
            anchor,
            replacement,
            total: 0,
        }
    }

    /// Rewrite any [`PROP_TEXT`] value equal to `anchor` to `replacement`.
    fn relabel(&self, props: &mut [(u16, moth_wire::tlv::Tlv)], changed: &mut u32) {
        for (key, val) in props.iter_mut() {
            if *key == PROP_TEXT {
                if let moth_wire::tlv::Tlv::Str(s) = val {
                    if *s == self.anchor {
                        *val = moth_wire::tlv::Tlv::Str(self.replacement.clone());
                        *changed += 1;
                    }
                }
            }
        }
    }
}

/// Phoenix property key carrying a node's string **identifier** (`main-app`,
/// `main-screen`, …). On-device recon (`docs/settings-ui.md`) showed the host
/// reflects this into a view's `accessibilityIdentifier` — the handle the
/// UIKit tap observer reads. Setting it on a Moth-owned row is how that row
/// becomes recognisable at tap time.
/// Phoenix property key `accessibilityId` (confirmed by decoding the build's
/// property-name table — the index of `"accessibilityId"` in it). The host
/// reflects this into a view's `accessibilityIdentifier`, which the UIKit tap
/// observer reads. Setting it on a row is how that row becomes routable.
const PROP_IDENT: u16 = 9;
/// Phoenix property key `accessibilityLabel` (key 11). Used to find the *row*
/// node to tag: the tappable row carries the label, while its inner value/text
/// node carries [`PROP_TEXT`]. Tagging the value node is useless — the row's
/// own id shadows it during the observer's hit-walk — so we match the row by
/// its label.
const PROP_A11Y_LABEL: u16 = 11;

/// Overwrites the `accessibilityId` (key 9) of the **row** whose
/// `accessibilityLabel` (key 11) contains `anchor_label`, setting it to a Moth
/// identifier. The row is the node the observer reaches when any point inside
/// it is tapped, so tagging it (not its inner text node) is what makes a tap
/// route to a Moth action. Paired with [`SettingsLabelSink`] for the visible
/// "Moth" relabel.
pub struct IdentifierStamp {
    log: RingLog,
    anchor_label: String,
    identifier: String,
    total: u32,
}

impl IdentifierStamp {
    #[must_use]
    pub fn new(log: RingLog, anchor_label: String, identifier: String) -> Self {
        Self {
            log,
            anchor_label,
            identifier,
            total: 0,
        }
    }

    /// If `props` belongs to the anchor row (its `PROP_A11Y_LABEL` contains
    /// `anchor_label`), set its [`PROP_IDENT`] to the Moth identifier (adding
    /// the key if absent).
    fn stamp(&self, props: &mut Vec<(u16, moth_wire::tlv::Tlv)>, changed: &mut u32) {
        let is_anchor = props.iter().any(|(k, v)| {
            *k == PROP_A11Y_LABEL
                && matches!(v, moth_wire::tlv::Tlv::Str(s) if s.contains(&self.anchor_label))
        });
        if !is_anchor {
            return;
        }
        let ident = moth_wire::tlv::Tlv::Str(self.identifier.clone());
        if let Some((_, val)) = props.iter_mut().find(|(k, _)| *k == PROP_IDENT) {
            *val = ident;
        } else {
            props.push((PROP_IDENT, ident));
        }
        *changed += 1;
    }
}

impl Sink for IdentifierStamp {
    fn name(&self) -> &str {
        "identifier-stamp"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        if frame.kind() != FrameKind::UiOpBatch {
            return Action::Pass;
        }
        let Some(mut batch) = moth_ui::batch::decode_batch(&frame.bytes) else {
            return Action::Pass;
        };
        if batch.truncated {
            return Action::Pass;
        }
        let mut changed = 0u32;
        for op in &mut batch.ops {
            match op {
                moth_ui::batch::Op::CreateNode { props, .. }
                | moth_ui::batch::Op::SetNode { props, .. } => self.stamp(props, &mut changed),
                _ => {}
            }
        }
        if changed == 0 {
            return Action::Pass;
        }
        let out = moth_ui::batch::encode_batch(&batch);
        self.total += changed;
        self.log.push(format!(
            "identifier-stamp: tagged row {:?} with id={:?} ({changed}, total {})",
            self.anchor_label, self.identifier, self.total
        ));
        Action::Replace(out)
    }
}

impl Sink for SettingsLabelSink {
    fn name(&self) -> &str {
        "settings-label"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        if frame.kind() != FrameKind::UiOpBatch {
            return Action::Pass;
        }
        let Some(mut batch) = moth_ui::batch::decode_batch(&frame.bytes) else {
            return Action::Pass;
        };
        if batch.truncated {
            return Action::Pass; // don't rewrite a batch we can't fully rebuild
        }
        let mut changed = 0u32;
        for op in &mut batch.ops {
            match op {
                moth_ui::batch::Op::CreateNode { props, .. }
                | moth_ui::batch::Op::SetNode { props, .. } => self.relabel(props, &mut changed),
                moth_ui::batch::Op::SetNodeObject {
                    value: moth_wire::tlv::Tlv::Object(fields),
                    ..
                } => self.relabel(fields, &mut changed),
                _ => {}
            }
        }
        if changed == 0 {
            return Action::Pass;
        }
        let out = moth_ui::batch::encode_batch(&batch);
        self.total += changed;
        self.log.push(format!(
            "settings-label: relabeled {:?} -> {:?} ({changed}, total {})",
            self.anchor, self.replacement, self.total
        ));
        Action::Replace(out)
    }
}

/// UI recon for M5: decode guest→host UI-op batches with `moth-ui` and log the
/// view tree's shape — each `CreateNode`'s id/kind and any string-valued props
/// (so text nodes, the prop key that carries their text, and a safe node
/// template are all visible), plus `NodeList` child lists (so a mount container
/// can be chosen). Observe-only; a `budget` of logged lines bounds it so a
/// multi-KB batch can't flood the ring. Open the screen you want to augment and
/// read the decoded tree — unlike `BatchTap`'s truncated hex, this is complete
/// and already decoded.
pub struct UiProbe {
    log: RingLog,
    budget: usize,
    /// Kinds already logged, so each node kind is shown once (the first example
    /// is the template) without re-logging every node of a common kind.
    seen_kinds: std::collections::BTreeSet<String>,
    /// Id of the most recent node touched (`CreateNode`/`SetNode`/
    /// `SetNodeObject`) within the current batch. `NodeList` carries no owner on
    /// the wire — attachment is positional — so logging it alongside the
    /// preceding node id tests the "children attach to the previous node"
    /// hypothesis and names the container a Moth row would splice into.
    last_node: Option<u32>,
}

impl UiProbe {
    #[must_use]
    pub fn new(log: RingLog, budget: usize) -> Self {
        Self {
            log,
            budget,
            seen_kinds: std::collections::BTreeSet::new(),
            last_node: None,
        }
    }
}

/// Compact one-line summary of a prop list: every key, plus any string value
/// (clipped) so a node's text and its carrying key are visible without dumping
/// opaque numeric props.
fn summarize_props(props: &[(u16, moth_wire::tlv::Tlv)]) -> String {
    let keys: Vec<String> = props.iter().map(|(k, _)| k.to_string()).collect();
    let strings = prop_strings(props);
    format!(
        "keys=[{}]{}",
        keys.join(","),
        if strings.is_empty() {
            String::new()
        } else {
            format!(" str={{{}}}", strings.join(" "))
        }
    )
}

/// `key="clipped value"` for each non-empty string prop (≤40 chars).
fn prop_strings(props: &[(u16, moth_wire::tlv::Tlv)]) -> Vec<String> {
    props
        .iter()
        .filter_map(|(k, v)| match v {
            moth_wire::tlv::Tlv::Str(s) if !s.is_empty() => {
                let clipped: String = s.chars().take(40).collect();
                Some(format!("{k}={clipped:?}"))
            }
            _ => None,
        })
        .collect()
}

impl Sink for UiProbe {
    fn name(&self) -> &str {
        "ui-probe"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        if self.budget == 0 || frame.kind() != FrameKind::UiOpBatch {
            return Action::Pass;
        }
        let Some(batch) = moth_ui::batch::decode_batch(&frame.bytes) else {
            return Action::Pass;
        };
        // Owner tracking is per-batch: a `NodeList`'s owner is the node most
        // recently referenced *in the same batch*, never one bled in from a
        // previous frame.
        self.last_node = None;
        for op in &batch.ops {
            if self.budget == 0 {
                break;
            }
            match op {
                // Log the first node of each kind (so the `text`/switch/button
                // templates surface, not just containers) and any node that
                // already carries visible text.
                moth_ui::batch::Op::CreateNode { node, kind, props } => {
                    self.last_node = Some(*node);
                    let first_of_kind = self.seen_kinds.insert(kind.clone());
                    let has_text = props
                        .iter()
                        .any(|(_, v)| matches!(v, moth_wire::tlv::Tlv::Str(s) if !s.is_empty()));
                    if first_of_kind || has_text {
                        self.log.push(format!(
                            "ui: create #{node} kind={kind} {}",
                            summarize_props(props)
                        ));
                        self.budget -= 1;
                    }
                }
                // Row titles/labels are set here, after the node is created —
                // this is where the settings text actually travels.
                moth_ui::batch::Op::SetNode { node, props } => {
                    self.last_node = Some(*node);
                    let strings = prop_strings(props);
                    if !strings.is_empty() {
                        self.log
                            .push(format!("ui: set #{node} {}", strings.join(" ")));
                        self.budget -= 1;
                    }
                }
                moth_ui::batch::Op::SetNodeObject { node, value } => {
                    self.last_node = Some(*node);
                    if let moth_wire::tlv::Tlv::Object(fields) = value {
                        let strings = prop_strings(fields);
                        if !strings.is_empty() {
                            self.log
                                .push(format!("ui: setobj #{node} {}", strings.join(" ")));
                            self.budget -= 1;
                        }
                    }
                }
                moth_ui::batch::Op::NodeList(ids) => {
                    let head: Vec<u32> = ids.iter().take(12).copied().collect();
                    let owner = self
                        .last_node
                        .map_or_else(|| "?".to_string(), |n| format!("#{n}"));
                    self.log.push(format!(
                        "ui: children owner={owner} n={} ids={head:?}{}",
                        ids.len(),
                        if ids.len() > 12 { " …" } else { "" }
                    ));
                    self.budget -= 1;
                }
                moth_ui::batch::Op::Numeric(_) => {}
            }
        }
        Action::Pass // observe-only
    }
}

/// Candidate node ids embedded in a frame: every little-endian `u32` word in a
/// plausible id range (non-zero, below `MAX_PLAUSIBLE_ID`), scanned at every
/// byte offset so unaligned fields are not missed. Deduped, capped, in order of
/// first appearance. Cross-reference these against the ids [`UiProbe`] logs to
/// learn whether a view event names the node that was tapped.
const MAX_PLAUSIBLE_ID: u32 = 0x0010_0000;

fn candidate_ids(bytes: &[u8], cap: usize) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    if bytes.len() < 4 {
        return out;
    }
    for w in bytes.windows(4) {
        let v = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        if v != 0 && v < MAX_PLAUSIBLE_ID && !out.contains(&v) {
            out.push(v);
            if out.len() >= cap {
                break;
            }
        }
    }
    out
}

/// Recon probe for **inbound view events** (M-settings, step 1). Taps and other
/// view/host events arrive host→guest (see [`Direction::HostToGuest`]) as
/// host-call frames with no channel opcode — a direction no other sink watches,
/// since every existing probe is guest→host. To draw a native Moth settings
/// section we must know whether a tap names the node that was hit: if it does,
/// an injected interactive row can be recognised by its id and acted on with no
/// JS handler (the same watch-and-react shape that drove the toggle hijack).
///
/// That same direction also carries bulk dispatched gateway data (presence,
/// typing, message payloads), which would flood the ring, so this logs only
/// *small* frames (`payload <= max_payload`): a gesture event is a handful of
/// bytes, a gateway blob is not. For each kept frame it dumps the whole frame
/// (header included — the host header's 12 "reserved" bytes are a candidate
/// home for the node id) as hex + printable ASCII, plus the candidate ids.
/// `budget` bounds total lines. Observe-only; it never rewrites or drops a
/// frame — the dispatch path is the host's hot path and mutating it is unsafe
/// during recon.
pub struct ViewEventProbe {
    log: RingLog,
    budget: usize,
    /// Only frames whose payload is at most this many bytes are logged, biasing
    /// capture toward compact UI events and away from gateway data.
    max_payload: usize,
    /// How many leading bytes of the frame to render.
    max_dump: usize,
}

impl ViewEventProbe {
    #[must_use]
    pub fn new(log: RingLog, budget: usize, max_payload: usize, max_dump: usize) -> Self {
        Self {
            log,
            budget,
            max_payload,
            max_dump,
        }
    }
}

impl Sink for ViewEventProbe {
    fn name(&self) -> &str {
        "view-event-probe"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        // Cheap gates first: this runs on every host→guest dispatch.
        if self.budget == 0 || frame.direction != Direction::HostToGuest {
            return Action::Pass;
        }
        let Some(h) = frame.header() else {
            return Action::Pass; // not a recognised host→guest envelope
        };
        let payload = frame.payload();
        if payload.len() > self.max_payload {
            return Action::Pass; // gateway blob, not a view event
        }
        let n = frame.bytes.len().min(self.max_dump);
        let hex: String = frame.bytes[..n]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        let ascii: String = frame.bytes[..n]
            .iter()
            .map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        let ids = candidate_ids(frame.bytes.as_slice(), 10);
        self.log.push(format!(
            "view-event dlen={} plen={} ids={ids:?} :: {ascii} | {hex}{}",
            h.declared_len,
            payload.len(),
            if frame.bytes.len() > n { " …" } else { "" },
        ));
        self.budget -= 1;
        Action::Pass // observe-only; never mutate the dispatch path
    }
}

/// Runs a real plugin against live traffic (M6). Behind the `plugins` feature
/// because it pulls in the QuickJS runtime.
///
/// QuickJS is single-threaded (`!Send`), so the runtime lives on its own thread
/// and owns the loaded plugins. This sink works on **outbound message sends**
/// (REST `0x2b` with a JSON `"content"`): for each send it hands the content to
/// the runtime thread and **blocks on the reply** so the plugin's `onSend`
/// verdict can be applied synchronously —
/// [`Verdict::Replace`](moth_api::Verdict::Replace) re-splices the new content
/// into the frame byte-exact and returns [`Action::Replace`],
/// [`Verdict::Drop`](moth_api::Verdict::Drop) returns [`Action::Drop`], and
/// [`Verdict::Keep`](moth_api::Verdict::Keep) passes it through.
///
/// The wait is bounded (`VERDICT_TIMEOUT`) and **fails open**: if the runtime
/// thread is gone, wedged, or slow, the original frame passes unchanged rather
/// than blocking Discord's bridge thread. Only message-send frames pay the
/// round-trip; everything else returns immediately.
#[cfg(feature = "plugins")]
pub struct PluginSink {
    tx: std::sync::mpsc::Sender<VerdictReq>,
    log: RingLog,
}

/// A content string plus the channel the runtime thread replies on.
#[cfg(feature = "plugins")]
type VerdictReq = (String, std::sync::mpsc::Sender<moth_api::Verdict>);

/// Upper bound on how long the bridge thread waits for a plugin verdict before
/// failing open. JS runs in well under a millisecond; this only guards against
/// a wedged runtime.
#[cfg(feature = "plugins")]
const VERDICT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

#[cfg(feature = "plugins")]
impl PluginSink {
    /// Spawn the runtime thread, load `plugin`, and serve verdicts.
    #[must_use]
    pub fn new(log: RingLog, plugin: moth_runtime::Plugin) -> Self {
        use moth_runtime::PluginRuntime as _;
        let (tx, rx) = std::sync::mpsc::channel::<VerdictReq>();
        let thread_log = log.clone();
        std::thread::spawn(move || {
            let id = plugin.id.clone();
            let mut rt = moth_runtime::engine::JsRuntime::new();
            match rt.load(plugin) {
                Ok(()) => thread_log.push(format!("plugin: loaded {id}")),
                Err(e) => thread_log.push(format!("plugin: load failed {id}: {e}")),
            }
            // One verdict at a time, in order; the runtime is never touched from
            // another thread.
            while let Ok((content, reply)) = rx.recv() {
                let _ = reply.send(rt.on_send(&id, &content));
            }
        });
        Self { tx, log }
    }
}

/// Extract the value of a JSON `"content":"..."` field (naive: stops at the
/// first unescaped quote). Enough to read outbound message text.
#[cfg(feature = "plugins")]
fn json_content(bytes: &[u8]) -> Option<String> {
    let needle = b"\"content\":\"";
    let start = bytes.windows(needle.len()).position(|w| w == needle)? + needle.len();
    let rest = &bytes[start..];
    let end = rest.iter().position(|&b| b == b'"')?;
    core::str::from_utf8(&rest[..end]).ok().map(str::to_owned)
}

/// Rebuild a frame with the JSON `"content"` value replaced by `new`, JSON-escaped.
///
/// Only the trailing body changes length; the header's `declared_len` is the
/// request-descriptor object's length (unchanged) and the host reads the body as
/// the remainder of the buffer, so no length field needs rewriting — the new
/// buffer's own length carries the delta. The value boundary matches
/// [`json_content`] (first `"`), so extraction and splice stay consistent.
/// Returns `None` if there is no content field to replace.
#[cfg(feature = "plugins")]
fn splice_content(bytes: &[u8], new: &str) -> Option<Vec<u8>> {
    let needle = b"\"content\":\"";
    let start = bytes.windows(needle.len()).position(|w| w == needle)? + needle.len();
    let value_end = start + bytes[start..].iter().position(|&b| b == b'"')?;
    let mut out = Vec::with_capacity(bytes.len() + new.len());
    out.extend_from_slice(&bytes[..start]);
    json_escape_into(new, &mut out);
    out.extend_from_slice(&bytes[value_end..]);
    Some(out)
}

/// Append `s` to `out` as the inside of a JSON string (no surrounding quotes),
/// escaping the characters JSON requires so the rewritten body stays valid.
/// UTF-8 bytes pass through unchanged.
#[cfg(feature = "plugins")]
fn json_escape_into(s: &str, out: &mut Vec<u8>) {
    for &b in s.as_bytes() {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            0x08 => out.extend_from_slice(b"\\b"),
            0x0c => out.extend_from_slice(b"\\f"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            c if c < 0x20 => out.extend_from_slice(format!("\\u{c:04x}").as_bytes()),
            c => out.push(c),
        }
    }
}

#[cfg(feature = "plugins")]
impl Sink for PluginSink {
    fn name(&self) -> &str {
        "plugin"
    }

    fn on_frame(&mut self, frame: &Frame) -> Action {
        // Outbound message sends only: REST channel with a JSON content field.
        if frame.header().and_then(|h| h.opcode) != Some(0x2b) {
            return Action::Pass;
        }
        let Some(content) = json_content(&frame.bytes) else {
            return Action::Pass;
        };
        // Ask the runtime thread and wait (bounded) for the verdict. Any failure
        // to get one fails open — the original frame goes through untouched.
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if self.tx.send((content.clone(), reply_tx)).is_err() {
            return Action::Pass; // runtime thread gone
        }
        match reply_rx.recv_timeout(VERDICT_TIMEOUT) {
            Ok(moth_api::Verdict::Keep) => {
                self.log.push(format!("plugin: kept {content:?}"));
                Action::Pass
            }
            Ok(moth_api::Verdict::Replace(new)) => match splice_content(&frame.bytes, &new) {
                Some(out) => {
                    self.log
                        .push(format!("plugin: replaced {content:?} -> {new:?}"));
                    Action::Replace(out)
                }
                None => {
                    self.log
                        .push(format!("plugin: replace skipped (no content) {content:?}"));
                    Action::Pass
                }
            },
            Ok(moth_api::Verdict::Drop) => {
                self.log.push(format!("plugin: dropped {content:?}"));
                Action::Drop
            }
            Err(_) => {
                self.log
                    .push(format!("plugin: timeout, passed {content:?}"));
                Action::Pass
            }
        }
    }
}

#[cfg(all(target_os = "ios", feature = "ios-bridge"))]
pub mod ios;

#[cfg(all(target_os = "ios", feature = "uikit"))]
pub mod uikit;

#[cfg(test)]
mod tests {
    use super::*;
    use moth_wire::{Direction, Frame};

    struct Tag(&'static str);
    impl Sink for Tag {
        fn name(&self) -> &str {
            self.0
        }
        fn on_frame(&mut self, f: &Frame) -> Action {
            let mut b = f.bytes.clone();
            b.push(b'!');
            Action::Replace(b)
        }
    }
    struct Dropper;
    impl Sink for Dropper {
        fn name(&self) -> &str {
            "drop"
        }
        fn on_frame(&mut self, _: &Frame) -> Action {
            Action::Drop
        }
    }

    fn frame() -> Frame {
        Frame {
            direction: Direction::GuestToHost,
            bytes: vec![1, 0, 0, 0],
        }
    }

    #[test]
    fn chain_rewrites_in_order() {
        let mut c = SinkChain::new();
        c.install(Box::new(Tag("a")));
        c.install(Box::new(Tag("b")));
        let out = c.run(frame()).unwrap();
        assert_eq!(out.bytes, vec![1, 0, 0, 0, b'!', b'!']);
    }

    #[test]
    fn drop_stops_chain() {
        let mut c = SinkChain::new();
        c.install(Box::new(Dropper));
        c.install(Box::new(Tag("never")));
        assert!(c.run(frame()).is_none());
    }

    #[test]
    fn frame_logger_passes_unchanged() {
        let mut c = SinkChain::new();
        c.install(Box::new(FrameLogger::default()));
        let out = c.run(frame()).unwrap();
        assert_eq!(out.bytes, vec![1, 0, 0, 0]);
    }

    #[test]
    fn process_seam_runs_global_chain() {
        // Uses the process-wide chain; install a dropper and confirm the seam
        // reports the drop. (Runs in isolation from other tests' chain state is
        // not guaranteed, so only assert behaviour we just installed.)
        install_sink(Box::new(FrameLogger::default()));
        let before = installed_sinks();
        assert!(before >= 1);
        let out = process(Direction::HostToGuest, vec![0, 0, 0, 0, 9]);
        assert!(out.is_some(), "logger passes frames");
    }

    #[test]
    fn ring_log_is_bounded_and_ordered() {
        let log = RingLog::new(2);
        log.push("a");
        log.push("b");
        log.push("c");
        assert_eq!(log.snapshot(), vec!["b".to_string(), "c".to_string()]);
        assert_eq!(log.len(), 2);
    }

    #[test]
    fn buffer_sink_captures_and_passes() {
        let log = RingLog::new(8);
        let mut c = SinkChain::new();
        c.install(Box::new(BufferSink::new(log.clone())));
        let out = c.run(frame()).unwrap();
        assert_eq!(out.bytes, vec![1, 0, 0, 0], "frame passes unchanged");
        let lines = log.snapshot();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("len=4"), "captured summary: {}", lines[0]);
    }

    // A real guest→host frame: op=0x34 (a store/settings channel), with the
    // string arg "account" in the payload.
    fn account_frame() -> Frame {
        Frame {
            direction: Direction::GuestToHost,
            bytes: vec![
                0x01, 0x00, 0x34, 0x00, 0xd9, 0x00, 0x00, 0x00, 0x8c, 0x00, 0x00, 0x00, 0x13, 0x00,
                0x00, 0x00, 0x08, 0x01, 0x00, 0x00, 0x00, 0x95, 0x01, 0x06, 0x07, 0x00, 0x00, 0x00,
                b'a', b'c', b'c', b'o', b'u', b'n', b't',
            ],
        }
    }

    #[test]
    fn method_tap_matches_opcode_and_logs() {
        let log = RingLog::new(8);
        let tap = MethodTap::new(log.clone(), 0x34);
        assert!(tap.matches(&account_frame()));
        let mut c = SinkChain::new();
        c.install(Box::new(MethodTap::new(log.clone(), 0x34)));
        let out = c.run(account_frame()).unwrap();
        assert_eq!(out.bytes.len(), 35, "tap passes the frame unchanged");
        let lines = log.snapshot();
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].contains("account"),
            "tap logged tokens: {}",
            lines[0]
        );
    }

    #[test]
    fn raw_tap_logs_full_payload_and_decode_state() {
        // op=0x23 frame whose object has one int field then an unproven tag.
        let f = Frame {
            direction: Direction::GuestToHost,
            bytes: vec![
                0x01, 0x00, 0x23, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x13, 0x00,
                0x00, 0x00, // header: op=0x23, plen=19
                0x08, 0x02, 0x00, 0x00, 0x00, 0xa1, 0x01, 0x03, 0x0d, 0x00, 0x00, 0x00, 0x14, 0x03,
                0x07, 0x02, 0x00, 0x00, 0x00, // one int field, then tag 0x07 (unknown)
            ],
        };
        let log = RingLog::new(8);
        let mut c = SinkChain::new();
        c.install(Box::new(RawTap::new(log.clone(), 0x23, 192)));
        assert_eq!(
            c.run(f.clone()).unwrap().bytes.len(),
            35,
            "raw tap passes unchanged"
        );
        let line = &log.snapshot()[0];
        assert!(line.contains("raw op=0x23"), "{line}");
        assert!(line.contains("t=true"), "reports the truncation: {line}");

        // Gap-finder mode captures the same (partially-decoding) frame…
        let log2 = RingLog::new(8);
        let mut c2 = SinkChain::new();
        c2.install(Box::new(RawTap::truncated_only(log2.clone(), 512)));
        c2.run(f).unwrap();
        assert_eq!(log2.len(), 1, "gap-finder captures a truncated frame");
        // …but ignores a fully-decoding one.
        let log3 = RingLog::new(8);
        let mut c3 = SinkChain::new();
        c3.install(Box::new(RawTap::truncated_only(log3.clone(), 512)));
        c3.run(account_frame()).unwrap();
        assert_eq!(log3.len(), 0, "gap-finder ignores fully-decoded frames");
    }

    #[test]
    fn roundtrip_rebuilds_frame_byte_exact_and_replaces() {
        // account_frame is op=0x34 with a fully-decoding object payload.
        let rt = RoundtripRewrite::new(RingLog::new(2), 0x34);
        let rebuilt = rt.rebuild(&account_frame()).expect("rebuilds");
        assert_eq!(rebuilt, account_frame().bytes, "byte-exact rebuild");

        let log = RingLog::new(4);
        let mut c = SinkChain::new();
        c.install(Box::new(RoundtripRewrite::new(log.clone(), 0x34)));
        let out = c.run(account_frame()).expect("not dropped");
        assert_eq!(
            out.bytes,
            account_frame().bytes,
            "frame unchanged end to end"
        );
        assert!(
            log.snapshot()[0].contains("exact=true"),
            "{}",
            log.snapshot()[0]
        );
    }

    #[test]
    fn roundtrip_ignores_other_opcodes() {
        let rt = RoundtripRewrite::new(RingLog::new(2), 0x99);
        assert!(rt.rebuild(&account_frame()).is_none());
    }

    // A guest→host 0x2b (REST) frame whose payload contains a URL.
    fn rest_frame(url: &str) -> Frame {
        let mut bytes = vec![
            0x01, 0x00, 0x2b, 0x00, 0x01, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, // 16-byte header, op=0x2b
        ];
        bytes.extend_from_slice(b"POST ");
        bytes.extend_from_slice(url.as_bytes());
        Frame {
            direction: Direction::GuestToHost,
            bytes,
        }
    }

    #[test]
    fn drop_match_drops_only_the_targeted_call() {
        let log = RingLog::new(4);
        let science = DropMatch::new(log.clone(), 0x2b, "v9/science", "analytics");
        assert!(science.matches(&rest_frame("https://discord.com/api/v9/science")));
        assert!(!science.matches(&rest_frame("https://discord.com/api/v9/users/@me")));
        // Right needle but wrong opcode → no match.
        assert!(!DropMatch::new(log.clone(), 0x34, "v9/science", "x")
            .matches(&rest_frame("https://discord.com/api/v9/science")));

        let mut c = SinkChain::new();
        c.install(Box::new(DropMatch::new(
            log.clone(),
            0x2b,
            "v9/science",
            "analytics",
        )));
        assert!(
            c.run(rest_frame("https://discord.com/api/v9/science"))
                .is_none(),
            "targeted call is dropped"
        );
        assert!(
            c.run(rest_frame("https://discord.com/api/v9/users/@me"))
                .is_some(),
            "other calls pass"
        );
        assert!(log.snapshot().iter().any(|l| l.contains("DROP op=0x2b")));
    }

    #[test]
    fn theme_remaps_only_listed_colors() {
        use moth_wire::tlv::Tlv;
        // Two color props: one listed in the theme (remapped), one not (kept).
        let frame = Frame {
            direction: Direction::GuestToHost,
            bytes: moth_ui::batch::encode_ops(&[moth_ui::batch::Op::SetNode {
                node: 7,
                props: vec![
                    (PROP_BG_COLOR, Tlv::I64(0xff58_65f2)), // blurple -> remapped
                    (90, Tlv::I64(0xff10_1010)),            // not in theme -> kept
                ],
            }]),
        };
        let mut c = SinkChain::new();
        c.install(Box::new(ThemeSink::new(
            RingLog::new(4),
            &[(0xff58_65f2, 0xff8a_2be2)],
        )));
        let out = c.run(frame).expect("not dropped");
        let back = moth_ui::batch::decode_batch(&out.bytes).unwrap();
        let moth_ui::batch::Op::SetNode { props, .. } = &back.ops[0] else {
            panic!();
        };
        assert_eq!(props[0].1, Tlv::I64(0xff8a_2be2), "listed color remapped");
        assert_eq!(props[1].1, Tlv::I64(0xff10_1010), "unlisted color kept");
    }

    fn frame_2b(descriptor: &[u8], body: &[u8]) -> Frame {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&1u16.to_le_bytes()); // tag=1 guest->host
        bytes.extend_from_slice(&0x2bu16.to_le_bytes()); // opcode
        bytes.extend_from_slice(&0u32.to_le_bytes()); // id
        bytes.extend_from_slice(&1u32.to_le_bytes()); // seq
        bytes.extend_from_slice(&(descriptor.len() as u32).to_le_bytes()); // declared_len
        bytes.extend_from_slice(descriptor);
        bytes.extend_from_slice(body);
        Frame {
            direction: Direction::GuestToHost,
            bytes,
        }
    }

    #[test]
    fn plugin_toggle_flips_switch_on_matching_proto_body() {
        use std::sync::{Arc, Mutex};
        let state = Arc::new(Mutex::new(None::<bool>));
        let s = state.clone();
        let mut t = PluginToggleSink::new(
            RingLog::new(4),
            b"FIELD9=on".to_vec(),
            b"FIELD9=off".to_vec(),
            Box::new(move |enabled| *s.lock().unwrap() = Some(enabled)),
        );
        // The hijacked toggle's ON write → plugins enabled.
        t.on_frame(&frame_2b(
            b"PATCH /users/@me/settings-proto/1",
            b"..FIELD9=on..",
        ));
        assert_eq!(*state.lock().unwrap(), Some(true));
        // Its OFF write → disabled.
        t.on_frame(&frame_2b(
            b"PATCH /users/@me/settings-proto/1",
            b"..FIELD9=off..",
        ));
        assert_eq!(*state.lock().unwrap(), Some(false));
        // A different setting's write → no change.
        *state.lock().unwrap() = None;
        t.on_frame(&frame_2b(
            b"PATCH /users/@me/settings-proto/1",
            b"..OTHER=on..",
        ));
        assert_eq!(*state.lock().unwrap(), None);
        // A non-settings REST call → no change.
        t.on_frame(&frame_2b(b"POST /channels/1/messages", b"..FIELD9=on.."));
        assert_eq!(*state.lock().unwrap(), None);
    }

    #[test]
    fn plugin_toggle_matches_real_captured_bodies() {
        // The exact bodies captured on-device for the dedicated toggle, and the
        // exact signatures pinned in moth-loader.
        use std::sync::{Arc, Mutex};
        let state = Arc::new(Mutex::new(None::<bool>));
        let s = state.clone();
        let mut t = PluginToggleSink::new(
            RingLog::new(4),
            b"\"WgQaAggB\"".to_vec(),
            b"\"WgIaAA==\"".to_vec(),
            Box::new(move |e| *s.lock().unwrap() = Some(e)),
        );
        let url = b"PATCH /users/@me/settings-proto/1";
        t.on_frame(&frame_2b(url, br#"{"settings":"WgQaAggB"}"#));
        assert_eq!(*state.lock().unwrap(), Some(true), "ON body enables");
        t.on_frame(&frame_2b(url, br#"{"settings":"WgIaAA=="}"#));
        assert_eq!(*state.lock().unwrap(), Some(false), "OFF body disables");
        // A full-proto sync whose big base64 happens to contain WgQaAggB as a
        // substring must NOT match — the pinned quotes anchor a complete value.
        *state.lock().unwrap() = None;
        t.on_frame(&frame_2b(
            url,
            br#"{"settings":"Yq4KWgQaAggBmorebase64=="}"#,
        ));
        assert_eq!(*state.lock().unwrap(), None, "substring must not match");
    }

    #[test]
    fn plugin_toggle_inert_when_unpinned() {
        use std::sync::{Arc, Mutex};
        let fired = Arc::new(Mutex::new(false));
        let f = fired.clone();
        let mut t = PluginToggleSink::new(
            RingLog::new(4),
            Vec::new(),
            Vec::new(),
            Box::new(move |_| *f.lock().unwrap() = true),
        );
        t.on_frame(&frame_2b(
            b"PATCH /users/@me/settings-proto/1",
            b"..anything..",
        ));
        assert!(!*fired.lock().unwrap(), "inert sink must never fire");
    }

    #[test]
    fn settings_patch_probe_logs_only_settings_proto_bodies() {
        let log = RingLog::new(8);
        let mut p = SettingsPatchProbe::new(log.clone(), 16);
        // A settings-proto PATCH → body logged.
        p.on_frame(&frame_2b(
            b"PATCH /users/@me/settings-proto/1 ...",
            b"PROTO_DELTA_OFF",
        ));
        // A non-settings REST call → ignored.
        p.on_frame(&frame_2b(b"POST /channels/1/messages ...", b"ignore me"));
        let lines = log.snapshot();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains("settings-patch") && lines[0].contains("PROTO_DELTA_OFF"),
            "{lines:?}"
        );
    }

    #[test]
    fn theme_empty_remaps_passes_through() {
        let frame = Frame {
            direction: Direction::GuestToHost,
            bytes: moth_ui::batch::encode_ops(&[moth_ui::batch::Op::SetNode {
                node: 7,
                props: vec![(PROP_BG_COLOR, moth_wire::tlv::Tlv::I64(0xff58_65f2))],
            }]),
        };
        let original = frame.bytes.clone();
        let mut c = SinkChain::new();
        c.install(Box::new(ThemeSink::new(RingLog::new(4), &[])));
        let out = c.run(frame).expect("not dropped");
        assert_eq!(out.bytes, original);
    }

    #[test]
    fn tint_recolors_bg_color_prop() {
        // SetNode with key-90 color 0xff0a0a0c (dark) → recolored to MOTH_TINT.
        let frame = Frame {
            direction: Direction::GuestToHost,
            bytes: {
                let ops = vec![moth_ui::batch::Op::SetNode {
                    node: 7,
                    props: vec![(PROP_BG_COLOR, moth_wire::tlv::Tlv::I64(0xff0a_0a0c))],
                }];
                moth_ui::batch::encode_ops(&ops)
            },
        };
        let mut c = SinkChain::new();
        c.install(Box::new(TintSink::new(RingLog::new(4))));
        let out = c.run(frame.clone()).expect("not dropped");
        assert_ne!(out.bytes, frame.bytes, "color changed");
        let back = moth_ui::batch::decode_batch(&out.bytes).unwrap();
        let moth_ui::batch::Op::SetNode { props, .. } = &back.ops[0] else {
            panic!();
        };
        assert_eq!(props[0].1, moth_wire::tlv::Tlv::I64(MOTH_TINT));
    }

    #[test]
    fn settings_label_relabels_matching_text_byte_exact() {
        use moth_wire::tlv::Tlv;
        // A row whose visible value (key 499) is the anchor, plus an unrelated
        // string that must be left untouched.
        let frame = Frame {
            direction: Direction::GuestToHost,
            bytes: moth_ui::batch::encode_ops(&[
                moth_ui::batch::Op::SetNode {
                    node: 1059,
                    props: vec![(PROP_TEXT, Tlv::Str("All good".to_owned()))],
                },
                moth_ui::batch::Op::SetNode {
                    node: 1060,
                    props: vec![(PROP_TEXT, Tlv::Str("Leave me".to_owned()))],
                },
            ]),
        };
        let mut c = SinkChain::new();
        c.install(Box::new(SettingsLabelSink::new(
            RingLog::new(4),
            "All good".to_owned(),
            "All good · Moth: plugins on".to_owned(),
        )));
        let out = c.run(frame).expect("not dropped");
        let back = moth_ui::batch::decode_batch(&out.bytes).unwrap();
        // Matching row relabeled...
        let moth_ui::batch::Op::SetNode { props, .. } = &back.ops[0] else {
            panic!();
        };
        assert_eq!(
            props[0].1,
            Tlv::Str("All good · Moth: plugins on".to_owned())
        );
        // ...unrelated row untouched.
        let moth_ui::batch::Op::SetNode { props, .. } = &back.ops[1] else {
            panic!();
        };
        assert_eq!(props[0].1, Tlv::Str("Leave me".to_owned()));
    }

    #[test]
    fn settings_label_passes_through_when_no_anchor_match() {
        use moth_wire::tlv::Tlv;
        let frame = Frame {
            direction: Direction::GuestToHost,
            bytes: moth_ui::batch::encode_ops(&[moth_ui::batch::Op::SetNode {
                node: 7,
                props: vec![(PROP_TEXT, Tlv::Str("Something else".to_owned()))],
            }]),
        };
        let original = frame.bytes.clone();
        let mut c = SinkChain::new();
        c.install(Box::new(SettingsLabelSink::new(
            RingLog::new(4),
            "All good".to_owned(),
            "x".to_owned(),
        )));
        let out = c.run(frame).expect("not dropped");
        assert_eq!(out.bytes, original, "no match → frame unchanged");
    }

    #[test]
    fn identifier_stamp_tags_anchor_row_with_key9() {
        use moth_wire::tlv::Tlv;
        let frame = Frame {
            direction: Direction::GuestToHost,
            bytes: moth_ui::batch::encode_ops(&[
                // The anchor row, identified by its accessibilityLabel (key 11).
                moth_ui::batch::Op::SetNode {
                    node: 1196,
                    props: vec![(
                        PROP_A11Y_LABEL,
                        Tlv::Str("Account Standing, All good".to_owned()),
                    )],
                },
                // An unrelated row — must not be tagged.
                moth_ui::batch::Op::SetNode {
                    node: 1200,
                    props: vec![(PROP_A11Y_LABEL, Tlv::Str("Devices".to_owned()))],
                },
            ]),
        };
        let mut c = SinkChain::new();
        c.install(Box::new(IdentifierStamp::new(
            RingLog::new(4),
            "Account Standing".to_owned(),
            "moth.open".to_owned(),
        )));
        let out = c.run(frame).expect("not dropped");
        let back = moth_ui::batch::decode_batch(&out.bytes).unwrap();
        // Anchor row gains key 9 = the moth identifier (matched on a substring
        // of its label, so the ", All good" suffix doesn't matter).
        let moth_ui::batch::Op::SetNode { props, .. } = &back.ops[0] else {
            panic!();
        };
        let id = props.iter().find(|(k, _)| *k == PROP_IDENT);
        assert_eq!(id.map(|(_, v)| v), Some(&Tlv::Str("moth.open".to_owned())));
        // Unrelated row is untouched (no key 9 added).
        let moth_ui::batch::Op::SetNode { props, .. } = &back.ops[1] else {
            panic!();
        };
        assert!(props.iter().all(|(k, _)| *k != PROP_IDENT));
    }

    #[test]
    fn identifier_stamp_overwrites_existing_key9() {
        use moth_wire::tlv::Tlv;
        let frame = Frame {
            direction: Direction::GuestToHost,
            bytes: moth_ui::batch::encode_ops(&[moth_ui::batch::Op::SetNode {
                node: 1,
                props: vec![
                    (PROP_IDENT, Tlv::Str("Account Standing".to_owned())),
                    (
                        PROP_A11Y_LABEL,
                        Tlv::Str("Account Standing, All good".to_owned()),
                    ),
                ],
            }]),
        };
        let mut c = SinkChain::new();
        c.install(Box::new(IdentifierStamp::new(
            RingLog::new(4),
            "Account Standing".to_owned(),
            "moth.open".to_owned(),
        )));
        let out = c.run(frame).expect("not dropped");
        let back = moth_ui::batch::decode_batch(&out.bytes).unwrap();
        let moth_ui::batch::Op::SetNode { props, .. } = &back.ops[0] else {
            panic!();
        };
        // Exactly one key-9 entry, now the Moth id (no duplicate appended).
        let nines: Vec<_> = props.iter().filter(|(k, _)| *k == PROP_IDENT).collect();
        assert_eq!(nines.len(), 1);
        assert_eq!(nines[0].1, Tlv::Str("moth.open".to_owned()));
    }

    #[test]
    fn tint_ignores_non_color_i64_and_host_calls() {
        // key 90 but a non-color i64 (high bits set) is left alone.
        let ops = vec![moth_ui::batch::Op::SetNode {
            node: 7,
            props: vec![(PROP_BG_COLOR, moth_wire::tlv::Tlv::I64(0x1_0000_0000))],
        }];
        let frame = Frame {
            direction: Direction::GuestToHost,
            bytes: moth_ui::batch::encode_ops(&ops),
        };
        let mut c = SinkChain::new();
        c.install(Box::new(TintSink::new(RingLog::new(4))));
        assert_eq!(
            c.run(frame.clone()).unwrap().bytes,
            frame.bytes,
            "unchanged"
        );
        // A host-call frame is passed through untouched.
        let mut c2 = SinkChain::new();
        c2.install(Box::new(TintSink::new(RingLog::new(4))));
        assert_eq!(
            c2.run(account_frame()).unwrap().bytes,
            account_frame().bytes
        );
    }

    #[test]
    fn batch_roundtrip_replaces_exactly_and_passes_host_calls() {
        // A real SetNode batch round-trips byte-exact and is Replaced.
        let batch = Frame {
            direction: Direction::GuestToHost,
            bytes: vec![
                0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x02, 0x13, 0x00, 0x00, 0x01, 0x00, 0xeb, 0x00,
                0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x28, 0x40,
            ],
        };
        let mut c = SinkChain::new();
        c.install(Box::new(BatchRoundtrip::new(RingLog::new(4))));
        let out = c.run(batch.clone()).expect("not dropped");
        assert_eq!(out.bytes, batch.bytes, "batch rebuilt byte-exact");
        // A host-call frame (not a batch) is passed through untouched.
        let mut c2 = SinkChain::new();
        c2.install(Box::new(BatchRoundtrip::new(RingLog::new(4))));
        assert_eq!(
            c2.run(account_frame()).unwrap().bytes,
            account_frame().bytes
        );
    }

    #[test]
    fn batch_tap_captures_uiop_within_budget() {
        let batch = Frame {
            direction: Direction::GuestToHost,
            bytes: vec![0, 0, 0, 0, 0x01, 0x09, 0x01, 0, 0, 0, 0x2a, 0, 0, 0],
        };
        let log = RingLog::new(8);
        let mut c = SinkChain::new();
        c.install(Box::new(BatchTap::new(log.clone(), 64, 1)));
        c.run(batch.clone()).unwrap();
        c.run(batch).unwrap(); // over budget, ignored
                               // A host-call frame is not a batch, so it is never captured.
        c.run(account_frame()).unwrap();
        let lines = log.snapshot();
        assert_eq!(lines.len(), 1, "one batch within budget: {lines:?}");
        assert!(lines[0].starts_with("batch len=14"), "{}", lines[0]);
    }

    #[test]
    fn ui_probe_logs_text_nodes_and_children() {
        use moth_ui::batch::{encode_batch, Batch, Op};
        use moth_wire::tlv::Tlv;
        let batch = Batch {
            version: 1,
            ops: vec![
                Op::CreateNode {
                    node: 7,
                    kind: "text".to_owned(),
                    props: vec![(200, Tlv::Str("Settings".to_owned())), (12, Tlv::U32(1))],
                },
                Op::CreateNode {
                    node: 8,
                    kind: "scroll".to_owned(),
                    props: vec![],
                },
                // A second text node with NO string prop at creation: it must
                // still surface as the first example of its kind would — but
                // "text" is already seen, so it is skipped here and its label
                // arrives via SetNode below.
                Op::CreateNode {
                    node: 9,
                    kind: "text".to_owned(),
                    props: vec![(12, Tlv::U32(1))],
                },
                // Row title set after creation — the real settings path.
                Op::SetNode {
                    node: 9,
                    props: vec![(200, Tlv::Str("Appearance".to_owned())), (5, Tlv::True)],
                },
                Op::NodeList(vec![7, 8, 9]),
            ],
            truncated: false,
        };
        let frame = Frame {
            direction: Direction::GuestToHost,
            bytes: encode_batch(&batch),
        };
        let log = RingLog::new(16);
        let mut probe = UiProbe::new(log.clone(), 600);
        assert!(matches!(probe.on_frame(&frame), Action::Pass));
        let lines = log.snapshot();
        // First node of each kind is logged (template discovery), with its text.
        assert!(
            lines
                .iter()
                .any(|l| l.contains("kind=text") && l.contains("Settings")),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l.contains("kind=scroll")), "{lines:?}");
        // The common kind ("text") is logged once: node #9's creation is not.
        assert!(!lines.iter().any(|l| l.contains("create #9")), "{lines:?}");
        // ...but its label, set via SetNode, is captured.
        assert!(
            lines
                .iter()
                .any(|l| l.contains("set #9") && l.contains("Appearance")),
            "{lines:?}"
        );
        // The child list names its owner (the preceding node, #9) so the
        // settings container to splice into is identifiable.
        assert!(
            lines.iter().any(|l| l.contains("children owner=#9 n=3")),
            "{lines:?}"
        );
    }

    #[cfg(feature = "plugins")]
    #[test]
    fn json_content_extracts_message_text() {
        assert_eq!(
            super::json_content(br#"POST {"content":"hi there","nonce":"1"}"#),
            Some("hi there".to_string())
        );
        assert_eq!(super::json_content(b"GET /api/v9/users/@me"), None);
    }

    #[cfg(feature = "plugins")]
    #[test]
    fn splice_content_rewrites_body_and_keeps_rest() {
        // Simulated frame: a header/object prefix, then the JSON body.
        let frame = br#"\x01HDR{"content":"brb","nonce":"42","tts":false}"#;
        // Equal length.
        let eq = super::splice_content(frame, "foo").unwrap();
        assert_eq!(eq, br#"\x01HDR{"content":"foo","nonce":"42","tts":false}"#);
        // Grow: everything after the value is preserved verbatim.
        let grow = super::splice_content(frame, "be right back").unwrap();
        assert_eq!(
            grow,
            br#"\x01HDR{"content":"be right back","nonce":"42","tts":false}"#
        );
        assert_eq!(
            grow.len(),
            frame.len() + ("be right back".len() - "brb".len())
        );
        // Shrink.
        let shrink = super::splice_content(frame, "k").unwrap();
        assert_eq!(
            shrink,
            br#"\x01HDR{"content":"k","nonce":"42","tts":false}"#
        );
        // No content field -> None.
        assert_eq!(super::splice_content(b"GET /api/v9/users/@me", "x"), None);
    }

    #[cfg(feature = "plugins")]
    #[test]
    fn splice_content_json_escapes_replacement() {
        let frame = br#"{"content":"hi"}"#;
        let out = super::splice_content(frame, "a\"b\\c\n").unwrap();
        assert_eq!(&out, br#"{"content":"a\"b\\c\n"}"#);
        // Result parses: the body stays valid JSON after the splice.
        let s = core::str::from_utf8(&out).unwrap();
        assert!(s.starts_with(r#"{"content":"a\"b\\c\n"}"#));
    }

    #[test]
    fn contains_matches_and_rejects() {
        assert!(contains(b"abcdef", b"cde"));
        assert!(!contains(b"abcdef", b"xyz"));
        assert!(contains(b"abc", b"")); // empty needle
        assert!(!contains(b"ab", b"abc")); // needle longer than haystack
    }

    #[test]
    fn method_tap_ignores_other_opcodes_and_directions() {
        let log = RingLog::new(8);
        // Different opcode → no match.
        assert!(!MethodTap::new(log.clone(), 0x39).matches(&account_frame()));
        // Right opcode but scoped to the other direction → no match.
        assert!(!MethodTap::new(log.clone(), 0x34)
            .on(Direction::HostToGuest)
            .matches(&account_frame()));
    }

    /// Build a host→guest frame: tag `4`, 12 reserved bytes, `declared_len`,
    /// then payload (see `BridgeHeader`).
    fn hg_frame(reserved: [u8; 12], payload: &[u8]) -> Frame {
        let mut bytes = vec![4u8, 0, 0, 0];
        bytes.extend_from_slice(&reserved);
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(payload);
        Frame {
            direction: Direction::HostToGuest,
            bytes,
        }
    }

    #[test]
    fn candidate_ids_scans_unaligned_and_dedupes() {
        // id 0x1302 at an unaligned offset, 0 skipped, a huge word skipped,
        // and a repeat deduped.
        let mut buf = vec![0xffu8]; // offset 1 start → unaligned
        buf.extend_from_slice(&0x1302u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes()); // zero → skipped
        buf.extend_from_slice(&0xdead_beefu32.to_le_bytes()); // too big → skipped
        buf.extend_from_slice(&0x1302u32.to_le_bytes()); // repeat → deduped
        let ids = candidate_ids(&buf, 10);
        assert!(ids.contains(&0x1302));
        assert!(!ids.contains(&0));
        assert!(!ids.contains(&0xdead_beef));
        assert_eq!(ids.iter().filter(|&&v| v == 0x1302).count(), 1);
    }

    #[test]
    fn view_event_probe_logs_small_inbound_and_surfaces_ids() {
        let log = RingLog::new(8);
        let mut p = ViewEventProbe::new(log.clone(), 16, 160, 64);
        // A compact tap-like event naming node 0x1302.
        let payload = 0x1302u32.to_le_bytes();
        assert!(matches!(
            p.on_frame(&hg_frame([0; 12], &payload)),
            Action::Pass
        ));
        let line = &log.snapshot()[0];
        assert!(line.contains("view-event"), "got: {line}");
        assert!(line.contains("4866"), "id not surfaced: {line}"); // 0x1302
    }

    #[test]
    fn view_event_probe_skips_large_payloads_and_outbound() {
        let log = RingLog::new(8);
        let mut p = ViewEventProbe::new(log.clone(), 16, 32, 64);
        // Too-large payload (gateway blob) → skipped.
        let big = vec![7u8; 64];
        assert!(matches!(p.on_frame(&hg_frame([0; 12], &big)), Action::Pass));
        // Outbound frame, even if small → skipped (wrong direction).
        let out = Frame {
            direction: Direction::GuestToHost,
            bytes: vec![1, 0, 0x2b, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3],
        };
        assert!(matches!(p.on_frame(&out), Action::Pass));
        assert!(log.snapshot().is_empty(), "nothing should have been logged");
    }

    #[test]
    fn ui_probe_names_nodelist_owner() {
        use moth_ui::batch::{encode_ops, Op};
        use moth_wire::tlv::Tlv;
        let log = RingLog::new(8);
        let mut p = UiProbe::new(log.clone(), 16);
        // A scroll container, then its child list: the list's owner is #500.
        let bytes = encode_ops(&[
            Op::CreateNode {
                node: 500,
                kind: "scroll".to_owned(),
                props: vec![(PROP_TEXT, Tlv::Str("Settings".to_owned()))],
            },
            Op::NodeList(vec![501, 502, 503]),
        ]);
        p.on_frame(&Frame {
            direction: Direction::GuestToHost,
            bytes,
        });
        let children = log
            .snapshot()
            .into_iter()
            .find(|l| l.contains("children"))
            .expect("a children line");
        assert!(children.contains("owner=#500"), "got: {children}");
    }
}
