//! What the engines of the two sides tell each other: a prompt the player
//! triggered, a purchase the player confirmed. It travels with the game's
//! remotes, so in order with them. A modified client sends whatever it likes,
//! so the server takes only what `FROM_CLIENT` lists, and the sender is the
//! player of the connection: no message names one.
use crate::runtime::{Runtime, Xfer};
use rbx_dom_weak::types::Ref;

/// The domain a message is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reader {
    GuiInput,
    WebSocial,
}

impl Reader {
    /// The first argument of its messages.
    const fn mark(self) -> &'static [u8] {
        match self {
            Reader::GuiInput => b"\x01rustudio.gui_input",
            Reader::WebSocial => b"\x01rustudio.web_social",
        }
    }

    /// The start of a message to it.
    pub(crate) fn message(self) -> Vec<Xfer> {
        vec![Xfer::Str(self.mark().into())]
    }

    fn reads(self, args: &[Xfer]) -> bool {
        args.first().is_some_and(|a| is_word(a, self.mark()))
    }
}

/// An argument after a message's words.
#[derive(Clone, Copy)]
enum Arg {
    Flag,
    /// An asset's, a pass's, a product's or a bundle's.
    Id,
    /// A subscription's or a commerce product's id, such as `EXP-123`.
    Name,
}

impl Arg {
    fn fits(self, x: &Xfer) -> bool {
        match (self, x) {
            (Arg::Flag, Xfer::Bool(_)) => true,
            (Arg::Id, Xfer::Num(n)) => *n >= 1.0 && *n < i64::MAX as f64 && n.fract() == 0.0,
            // (MarketplaceService takes no longer one)
            (Arg::Name, Xfer::Str(s)) => {
                (1..=25).contains(&s.len()) && s.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
            }
            _ => false,
        }
    }
}

/// All a client tells the server: the class of the instance it is about, who
/// reads it, its words (`|` between those it chooses from) and its arguments.
/// A client can send nothing else (`from_client` checks both ends).
const FROM_CLIENT: &[(&str, Reader, &[&str], &[Arg])] = &[
    ("ProximityPrompt", Reader::GuiInput, &["Triggered"], &[]),
    ("ProximityPrompt", Reader::GuiInput, &["TriggerEnded"], &[]),
    ("ProximityPrompt", Reader::GuiInput, &["PromptButtonHoldBegan"], &[]),
    ("ProximityPrompt", Reader::GuiInput, &["PromptButtonHoldEnded"], &[]),
    ("Dialog", Reader::GuiInput, &["SetDialogInUse"], &[Arg::Flag]),
    // The player pays in a prompt, and closes it (having paid, or not).
    ("DataModel", Reader::WebSocial, &["purchase", "Asset|GamePass|Product|Bundle"], &[Arg::Id]),
    ("DataModel", Reader::WebSocial, &["purchase", "Subscription|Commerce"], &[Arg::Name]),
    ("DataModel", Reader::WebSocial, &["purchase", "RobloxSubscription"], &[]),
    ("DataModel", Reader::WebSocial, &["finished", "Asset|GamePass|Product|Bundle"], &[Arg::Flag, Arg::Id]),
    ("DataModel", Reader::WebSocial, &["finished", "Subscription|Commerce"], &[Arg::Flag, Arg::Name]),
    ("DataModel", Reader::WebSocial, &["finished", "RobloxSubscription"], &[Arg::Flag]),
    ("DataModel", Reader::WebSocial, &["__social", "closed"], &[]),
];

fn is_word(x: &Xfer, word: &[u8]) -> bool {
    matches!(x, Xfer::Str(s) if s.as_ref() == word)
}

/// Whether the arguments start as an engine's message does. A game can fire a
/// RemoteEvent with the same ones: the class says which it is.
pub fn is_marked(args: &[Xfer]) -> bool {
    Reader::GuiInput.reads(args) || Reader::WebSocial.reads(args)
}

/// Who reads a client's message about an instance of `class`; None: nobody.
pub fn from_client(class: &str, args: &[Xfer]) -> Option<Reader> {
    FROM_CLIENT
        .iter()
        .find(|(about, reader, words, rest)| {
            *about == class
                && args.len() == 1 + words.len() + rest.len()
                && reader.reads(args)
                && words.iter().zip(&args[1..]).all(|(w, x)| w.split('|').any(|w| is_word(x, w.as_bytes())))
                && rest.iter().zip(&args[1 + words.len()..]).all(|(a, x)| a.fits(x))
        })
        .map(|row| row.1)
}

/// Whether what the server sent about `inst` is for the client's engine
/// (web_social's prompts) and not for a RemoteEvent's listeners.
pub fn is_from_server(rt: &Runtime, inst: Ref, args: &[Xfer]) -> bool {
    Reader::WebSocial.reads(args)
        && rt.world_mut().is_some_and(|w| w.d().class_of(inst).is_some_and(|c| c == "DataModel"))
}
