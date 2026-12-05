//! `moth-settings` — the in-client Moth surface: toggle plugins, per-plugin
//! settings and permission display, install from URL/file, and a log/console.
//!
//! It is itself drawn with `moth-ui` (UI-op batches), so it looks native. This
//! is the highest-leverage early feature because it is also the plugin/theme
//! manager. Built at M5 once UI-op encoding is in place.
//!
//! # Why a template, not synthesized props
//!
//! On-device we have only ever *modified* props of nodes the host already
//! created (the tint). We have never *created* a node, and synthesizing one
//! with guessed props risks the native renderer rejecting it or crashing. So
//! the render model does not invent nodes: it clones a [`NodeTemplate`] lifted
//! verbatim from a live batch and changes only the node id and the one string
//! prop that carries visible text. Every other prop is a value the host has
//! already accepted, which keeps node creation safe by construction.

use moth_ui::batch::Op;
use moth_wire::tlv::Tlv;

/// A row in the plugin manager.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginEntry {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// Capability ids to show on the consent/permission screen.
    pub granted: Vec<String>,
}

impl PluginEntry {
    /// The one-line label shown for this plugin (name + on/off state).
    #[must_use]
    pub fn label(&self) -> String {
        format!(
            "{} — {}",
            self.name,
            if self.enabled { "on" } else { "off" }
        )
    }
}

/// The Moth settings surface: the plugin list (themes and the log/console come
/// later).
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub plugins: Vec<PluginEntry>,
}

/// A real text node captured from a live UI-op batch, reused as a safe template
/// for the rows Moth draws. `kind` and `props` are copied verbatim from a node
/// the host already rendered; `string_key` is the prop key whose value is the
/// node's visible text, so the render model can swap in its own label while
/// leaving every other prop untouched.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeTemplate {
    pub kind: String,
    pub props: Vec<(u16, Tlv)>,
    pub string_key: u16,
}

impl NodeTemplate {
    /// Clone the template with `node` as its id and `text` as the value of the
    /// `string_key` prop. If the template has no `string_key` prop, one is
    /// appended (the host accepted the other props, and a text node without its
    /// string is the one case worth tolerating).
    #[must_use]
    pub fn instantiate(&self, node: u32, text: &str) -> Op {
        let mut props = self.props.clone();
        if let Some(slot) = props.iter_mut().find(|(k, _)| *k == self.string_key) {
            slot.1 = Tlv::Str(text.to_owned());
        } else {
            props.push((self.string_key, Tlv::Str(text.to_owned())));
        }
        Op::CreateNode {
            node,
            kind: self.kind.clone(),
            props,
        }
    }
}

/// Base of the node-id range Moth allocates for its own nodes. Chosen high
/// (ASCII `'M' << 16`) to stay clear of the host's ids; callers must not create
/// host-side collisions, so keep Moth nodes in this range.
pub const MOTH_NODE_BASE: u32 = 0x004D_0000;

impl Settings {
    /// Render the plugin list as `CreateNode` ops (one row per plugin, cloned
    /// from `row`), returning the ops together with the ids created so the
    /// caller can attach them to a container with [`Op::NodeList`].
    ///
    /// This is only the node *creation*; mounting the ids into a visible
    /// container, and handling a tap on a row, are the bridge's job once the
    /// container id and the tap/event channel are known from an on-device
    /// capture.
    #[must_use]
    pub fn render_rows(&self, row: &NodeTemplate) -> (Vec<Op>, Vec<u32>) {
        let mut ops = Vec::with_capacity(self.plugins.len());
        let mut ids = Vec::with_capacity(self.plugins.len());
        for (i, entry) in self.plugins.iter().enumerate() {
            let node = MOTH_NODE_BASE + u32::try_from(i).unwrap_or(u32::MAX);
            ops.push(row.instantiate(node, &entry.label()));
            ids.push(node);
        }
        (ops, ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moth_ui::batch::{decode_batch, encode_batch, Batch};

    fn template() -> NodeTemplate {
        // A plausible captured text node: a couple of opaque layout props the
        // host accepted, plus the string prop we will overwrite.
        NodeTemplate {
            kind: "text".to_owned(),
            props: vec![
                (12, Tlv::U32(1)),
                (90, Tlv::I64(-1)),
                (200, Tlv::Str("placeholder".to_owned())),
            ],
            string_key: 200,
        }
    }

    fn settings() -> Settings {
        Settings {
            plugins: vec![
                PluginEntry {
                    id: "text-replace".to_owned(),
                    name: "text-replace".to_owned(),
                    enabled: true,
                    granted: vec!["messages".to_owned()],
                },
                PluginEntry {
                    id: "quiet".to_owned(),
                    name: "quiet".to_owned(),
                    enabled: false,
                    granted: vec![],
                },
            ],
        }
    }

    #[test]
    fn label_reflects_enabled_state() {
        let s = settings();
        assert_eq!(s.plugins[0].label(), "text-replace — on");
        assert_eq!(s.plugins[1].label(), "quiet — off");
    }

    #[test]
    fn rows_clone_template_and_set_text() {
        let (ops, ids) = settings().render_rows(&template());
        assert_eq!(ids, vec![MOTH_NODE_BASE, MOTH_NODE_BASE + 1]);
        let Op::CreateNode { node, kind, props } = &ops[0] else {
            panic!("expected CreateNode");
        };
        assert_eq!(*node, MOTH_NODE_BASE);
        assert_eq!(kind, "text");
        // Only the string prop changed; the opaque props are carried verbatim.
        assert_eq!(props[0], (12, Tlv::U32(1)));
        assert_eq!(props[1], (90, Tlv::I64(-1)));
        assert_eq!(props[2], (200, Tlv::Str("text-replace — on".to_owned())));
    }

    #[test]
    fn appends_string_prop_when_template_lacks_one() {
        let mut t = template();
        t.props.pop(); // drop the string prop
        let op = t.instantiate(MOTH_NODE_BASE, "hi");
        let Op::CreateNode { props, .. } = op else {
            panic!();
        };
        assert_eq!(props.last(), Some(&(200, Tlv::Str("hi".to_owned()))));
    }

    #[test]
    fn rendered_rows_round_trip_through_the_real_encoder() {
        // The produced ops must survive moth-ui's own encode/decode byte-exact,
        // so what we hand the bridge is a batch the decoder round-trips.
        let (ops, _) = settings().render_rows(&template());
        let batch = Batch {
            version: 1,
            ops,
            truncated: false,
        };
        let bytes = encode_batch(&batch);
        assert_eq!(decode_batch(&bytes), Some(batch));
    }
}
