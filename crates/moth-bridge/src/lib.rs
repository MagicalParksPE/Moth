//! `moth-bridge` — the heart of Moth: intercept the Phoenix guest↔host bridge
//! and run every frame through a chain of sinks.
//!
//! On iOS the guest and host talk through two function-pointer slots in two
//! vtables inside `PhoenixFatClient`: a `dispatch` slot (host→guest) and a
//! `call` slot (guest→host). Moth locates both by signature
//! (`moth-sigscan`) and swaps them before the guest exists, saving the
//! originals and forwarding to them, so it observes the first frame in each
//! direction. The slot-swap itself is `unsafe`, iOS-only, and needs on-device
//! bring-up (milestone M2) — gated below.
//!
//! The *policy* layer is platform-independent and lives here now: the
//! [`Sink`] chain. Each frame passes through the installed sinks in order,
//! each acting on the previous one's output; a sink that panics is skipped and
//! the frame passes unmodified, so a bad plugin can never corrupt the stream.

use moth_wire::Frame;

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

/// iOS slot-swap bring-up. Unsafe, device-only, derived at M2.
#[cfg(target_os = "ios")]
pub mod ios {
    //! TODO(M2): locate the guest `dispatch` and host `call` vtable slots with
    //! `moth-sigscan`, swap each for a Moth trampoline, save the originals, and
    //! route frames through the [`super::SinkChain`] before forwarding. Mind
    //! the arm64 struct-return (x8) convention for the host-call answer, and
    //! the guest-thread/main-queue split for flushing injected frames.
}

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
}
