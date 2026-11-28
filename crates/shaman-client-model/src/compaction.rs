//! Why a Client refuses to ask a Session's Provider to compact now, before
//! anything is sent, in the words a reader is shown.

/// What a Session's Provider declares against a Compaction asked now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompactionRefusal {
    /// It compacts only when it chooses to.
    Unsupported,
    /// It compacts when asked, but takes no instructions for it.
    InstructionsUnsupported,
}

/// What the composer line says of `refusal`, naming the Provider where its
/// name is known.
pub fn compaction_refusal_text(refusal: CompactionRefusal, provider: Option<&str>) -> String {
    let provider = provider.unwrap_or("This session's provider");
    match refusal {
        CompactionRefusal::Unsupported => {
            format!(
                "{provider} compacts only when it chooses to, so it can't be asked to compact now"
            )
        }
        CompactionRefusal::InstructionsUnsupported => {
            format!("{provider} takes no instructions for a compaction; send /compact on its own")
        }
    }
}
