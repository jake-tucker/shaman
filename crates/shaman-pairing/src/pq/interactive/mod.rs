//! Experimental interactive pairing verification channel and state machines
//! (`shaman-interactive/1`, ADR-0118, #1126, #1130, #1143).
//!
//! Staged behind internal interfaces pending the coordinated cutover (#1146)
//! and UI wiring (#1144).

pub mod channel;
pub mod codec;
pub mod session;
pub mod wire;

#[cfg(test)]
mod tests;

pub use channel::{
    InteractiveAdmission, InteractiveAuthFailure, InteractiveChannelError,
    InteractiveClientChannel, InteractiveClientTls, InteractiveClientVerifier,
    InteractivePreProofPolicy, InteractiveServerChannel, InteractiveServerTls,
    interactive_client_config, interactive_client_config_with_resolver, interactive_server_config,
};
pub use codec::{
    COMMIT_DOMAIN, COMMITMENT_LEN, CanonicalRelayAddress, ChannelBinding, DIR_D_TO_L, DIR_L_TO_D,
    DirectionalCodes, EXPORTER_LABEL, EXPORTER_LEN, INTERACTIVE_ALPN, InvalidRelayAddress,
    ROLE_DESKTOP_SERVER, ROLE_LAPTOP_CLIENT, SALT_LEN, SHARE_LEN, SUITE_ID, TranscriptInputs,
    VERIFICATION_ALPHABET, VERIFICATION_CODE_CHARS, VerificationCode, VerificationCodeError,
    WipedArray, WipedBytes, WipedString, append_field, build_commitment_preimage,
    build_transcript_m, compute_commitment, derive_directional_codes, verify_commitment,
};
pub use session::{
    CancelOutcome, CloseNotice, CodeSubmissionError, DEFAULT_NETWORK_DEADLINE, DeliveredInvite,
    DesktopAttemptHandle, DesktopAttemptSpec, DesktopCloseReason, DesktopConnectionOutcome,
    DesktopInteractiveCoordinator, DesktopRejectReason, DesktopSubmitOutcome, DesktopUiState,
    INTERACTIVE_VERIFICATION_TIMEOUT, InteractiveRng, InteractiveRole, InteractiveTimings,
    InviteLiveness, LaptopAttemptHandle, LaptopCloseReason, LaptopInteractiveRunner,
    LaptopInteractiveSpec, LaptopStartError, LaptopSubmitOutcome, LaptopUiState, OpenAttemptError,
    OsInteractiveRng, RngError, UiOwnerId, prepare_laptop_attempt,
};
pub use wire::{
    FRAME_COMMITMENT, FRAME_COMMITMENT_LEN, FRAME_INVITE, FRAME_OPENING, FRAME_OPENING_LEN,
    FRAME_RESPONSE, FRAME_RESPONSE_LEN, MAX_INVITE_FRAME_PAYLOAD, WireError, WriteInviteOutcome,
    decode_commitment_frame, decode_invite_frame, decode_opening_frame, decode_response_frame,
    encode_commitment_frame, encode_invite_frame, encode_opening_frame, encode_response_frame,
    read_commitment_frame, read_invite_frame, read_opening_frame, read_response_frame,
    write_commitment_frame, write_invite_frame_tracked, write_opening_frame, write_response_frame,
};
