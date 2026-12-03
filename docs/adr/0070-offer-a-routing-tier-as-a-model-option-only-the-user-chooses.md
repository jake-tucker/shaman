# Offer a Routing Tier as a Model Option only the user chooses

_Amended by ADR-0082: there is no assignment any more. The tiers are read off the catalog Copilot lists rather than from a Session opened to learn them, so nothing here about a discovery Session, its deadline or its delete still holds. A Session opened with the Setting off takes a tier from its next Turn once the Setting is on, and a switch asks for a Fusion tier by the name the catalog gives it. Everything else here still governs a Routing Tier._

_Amended by ADR-0094: `begin_session` is removed; `spawn_subagent` continues to refuse any user-only Model Option such as a Routing Tier._

ADR 0060 has Shaman assert the assignment that makes Copilot offer Fusion's tiers. We decided a Routing Tier is a Model Option on Copilot's `auto`, present only while `provider.copilot.fusionTiers` is on, under a new `ModelOptionRole::RoutingTier` that always goes by the ID `routing_tier`, and no other option does, so that what reads a Selection can tell one with no catalog at hand.

Naming no tier already means the Provider's default, so taking that default stores none: the picker still shows it in force and the Selection text names it, a fresh Selection starts from none, and going back to it from another tier clears the one Copilot holds. So the Setting going off never has to say a Session left a tier nobody chose. The option's default is therefore always Copilot's own: where Copilot's default cannot be chosen, because it is disabled for the account or kept from a picker, `auto` offers no option at all.

The role itself carries who may choose it. Everything that takes a Selection from an Agent asks `is_the_users_alone` rather than knowing about Copilot: `list_providers` lists no such option, `spawn_subagent` and `begin_session` refuse one named, alike whether the user has any on offer, and a Session an Agent begins under the Landing takes none from it. A Subagent therefore runs on plain `auto`, an Errand never carries one, and the Setting pinning an Errand's Agent offers none.

The tiers are in `session.model.list` only, and only for a Session with the assignment, so a discovery opens a Session under an Errand's least-capable settings, lists, and deletes it. The Session lives on a task of its own and only the wait for its answer is bounded, at 15 seconds, so its delete follows its create however late the CLI answers. Whatever goes wrong costs `auto` its option and nothing else. A Provider's catalog depends on its Settings through two new `ProviderRuntime` methods, which refresh the catalog when the Setting changes and take away at once what it no longer offers, including from a catalog remembered across a restart. A discovery running as the Setting turns is followed by another.

Copilot holds a tier as Session state and claims it at a later Turn. Shaman switches to it as a Turn begins, and the Selection says what the user chose from then on, through the claim, because Copilot's `session.model_change` arrives only at the end of a Fusion Turn and says nothing Shaman does not already hold: per ADR 0005, the Selection is corrected only where Copilot says otherwise. It says so as an RPC error, or `session.auto_tier_switch_failed` once tried, and neither fails the Turn: the Turn runs on what Copilot holds, with a Status row saying why, through a new `ProviderEvent::AgentSelectionCorrected`.

With the Setting off Shaman clears a tier itself as the next Turn begins, even on a Session still holding the assignment, because a user who turns it off has said to stop spending on tiers. This goes further than ADR 0060, which left an open Session as it opened: the assignment stays until the Session resumes, but its Selection does not. A Session opened without the assignment and asked for a tier gets the same treatment rather than a refusal, since that is what the CLI would answer. Clearing without the assignment was checked live (docs/validation/copilot-routing-tier-selection.md).

Whether a tier can be had is left to Copilot on a Model that can take one. `normalize_selection` carries a tier the catalog no longer offers, or marks disabled, through to the Turn rather than refusing it from the last thing the catalog heard, so a remembered Selection never strands a Prompt. Which Models those are is a new `ProviderRuntime::takes_routing_tier`, answering false unless a Provider says otherwise, and the update refuses a tier on any other Model, as it would any unknown option. The catalog cannot answer this, since `auto` with the Setting off looks like any Model with no tier to offer.

## Considered Options

- **Stage the tier on `session.create`.** Rejected: `ProviderSessionRequest` carries no Selection, because a Session is created before Shaman knows one, and a create on a tier with no assignment fails at once. The first Turn switches as it does for any Option.
- **A Copilot case in the Broker.** Rejected: every future Provider's tier would have to repeat it, where a role asks nothing of the Broker.
- **A field on `ModelOptionDescriptor` for who may choose it.** Rejected for now: a Routing Tier is the only such option, and the role already names it.
- **Keep a Session on its tier until it resumes, once the Setting is off.** Rejected: an Experimental Setting that keeps spending after it is turned off is the wrong way to fail.
- **Act on `session.model_change`.** Rejected: `set_model` emits one at once, ahead of the Turn that claims the tier and naming no tier, so reading it as Copilot's word on the tier would take every switch for a refusal. A refusal has an event of its own.
- **Offer no default until a tier is chosen.** Rejected: the spec has Copilot's default preselected. A Selection naming none stays valid all the same, for a Subagent and for a Session from before the Setting.
- **Store the default the picker preselects.** Rejected: every new Session would name `balance`, and tell a fallback from a tier nobody chose once the Setting went off. Skipping that row instead would leave a Selection that says more than anyone chose.
- **Preselect the first tier that can be chosen when Copilot's default cannot, and store that one by name.** Rejected: a fresh Selection names none, and what Copilot routes on with none and its default disabled is unknown, so the picker would still show a tier in force that may not be what runs. Telling the two defaults apart would also take a new field on the option and a change to everything that reads it.
- **A field on `ModelDescriptor` saying a Model can take a tier.** Rejected: it would go on the wire and into the remembered catalog for the sake of a question only the Server hosting the Provider asks.

## Consequences

- A Session on the default follows Copilot's default if Copilot changes it. Only a tier that differed from the default when chosen stays put.
- An account whose default tier is disabled is offered no tier, even with others enabled. A Selection already naming one is still carried to Copilot, and reads as plain Auto, as it does while a discovery has failed. No such account has been seen.
- A Selection naming the default where no catalog can say so, as a script might with the Setting off, is carried like any tier and tells its Status row.
- Where Copilot refuses a tier and reports the default as what runs instead, or reports the default as what a Turn ran on, the Selection names none, as the user taking the default would. The Selection a Turn ran under and the one its Session stands under are then the same choice however it was reached, so going back to the default after a refusal leaves the Prompt Cache counted as written under the Selection standing. The refusal's Status row is told all the same.
- Each refresh opens and deletes a Session. It costs no credits, about 150ms the first time plus the listing, and leaves nothing in Copilot's picker or its store.
- A Selection naming a tier with the Setting off tells one Status row per Session, so a Landing that remembers one tells each new Session in turn.
- A tier Copilot moves on its own, with no refusal, goes unnoticed until the Session next opens. None was seen.
