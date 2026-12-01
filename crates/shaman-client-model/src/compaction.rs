//! Why a Client refuses to ask a Session's Provider to compact now, before
//! anything is sent, in the words a reader is shown.

use shaman_protocol::ManualCompactionRefusal;

/// What the composer line says of `refusal`, the one a Provider's declared
/// [`shaman_protocol::ManualCompaction`] makes as its server does, naming the
/// Provider where its name is known.
pub fn compaction_refusal_text(refusal: ManualCompactionRefusal, provider: Option<&str>) -> String {
    let provider = provider.unwrap_or("This session's provider");
    match refusal {
        ManualCompactionRefusal::Unsupported => {
            format!(
                "{provider} compacts only when it chooses to, so it can't be asked to compact now"
            )
        }
        ManualCompactionRefusal::InstructionsUnsupported => {
            format!("{provider} takes no instructions for a compaction; send /compact on its own")
        }
    }
}
