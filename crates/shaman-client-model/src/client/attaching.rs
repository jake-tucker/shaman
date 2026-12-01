//! Whether the draft in view may carry images, as the Provider it goes to
//! declares on its Origin's catalog: an image is refused before it is
//! attached where that Provider takes none, and a draft already holding one
//! — written on the Landing for a Provider that took images, then turned to
//! one that takes none — keeps it, saying so, and is not sent until the image
//! is removed or the Landing turns back. That warning stands beneath the
//! composer for as long as the draft holds such an image
//! ([`ClientModel::composer_notice`]), and goes with it.

use std::borrow::Cow;

use super::ClientModel;

/// What a reader attaching an image to a draft for `provider`, which takes
/// none, is told.
pub fn images_refused(provider: &str) -> String {
    format!("{provider} takes no images, so this one can't be attached")
}

/// What a draft holding an image for `provider`, which takes none, stands
/// under until the image is removed or another Provider chosen.
pub fn images_held(provider: &str) -> String {
    format!("{provider} takes no images; remove the image or switch provider")
}

impl ClientModel {
    /// The name of the Provider the draft in view goes to, where its
    /// Origin's catalog says it takes no images.
    fn imageless_provider_in_view(&self) -> Option<String> {
        let (origin, provider) = self.provider_in_view()?;
        (!self
            .model_picker
            .capabilities_on(&origin, &provider)
            .supports_image_attachments)
            .then(|| {
                self.model_picker
                    .display_name_on(&origin, &provider)
                    .to_owned()
            })
    }

    /// Why an image may not be attached to the draft in view now, naming
    /// its Provider; `None` where it may.
    pub fn image_attachment_refusal(&self) -> Option<String> {
        self.imageless_provider_in_view()
            .map(|provider| images_refused(&provider))
    }

    /// What the composer line says: whatever the model last said there, or
    /// else the standing warning of a draft holding an image its Provider
    /// takes none of ([`Self::held_images_warning`]). Clients draw this
    /// beneath the composer rather than [`Self::composer_line`], which says
    /// only what was said.
    pub fn composer_notice(&self) -> Option<Cow<'_, str>> {
        self.composer_line()
            .map(Cow::Borrowed)
            .or_else(|| self.held_images_warning().map(Cow::Owned))
    }

    /// What the draft in view stands under while it holds an image its
    /// Provider takes none of; `None` where it holds none, or its Provider
    /// takes them.
    pub fn held_images_warning(&self) -> Option<String> {
        let holds_images = self
            .drafts
            .get(&self.draft_in_view())
            .is_some_and(|draft| draft.bindings().attachments().next().is_some());
        if !holds_images {
            return None;
        }
        self.imageless_provider_in_view()
            .map(|provider| images_held(&provider))
    }
}
