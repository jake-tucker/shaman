# Carry model mentions as prompt text

A model mention names a provider and model for the agent. A skill invocation needs a binding and admission checks because Shaman delivers it through the provider's native interface (ADR-0014). A mention only conveys a name, so the TUI and desktop app write `model:<provider>/<model>` into the prompt using the exact identifiers the broker accepts. The same text survives copying, history and session moves. Losing access to a model never prevents a prompt that mentions it from being sent.

The composer uses the same provider-first order for a qualified search such as `&copilot/opus`. Only the first slash separates the provider from the model because a model ID can itself contain slashes. Choosing a result replaces the search with the full reference. Both clients can recognise that reference from the text alone, including when pasted or recalled.

The client offers one result per provider and model ID pair across the catalogs it can read. A machine name would tie the reference to one client's view of its pairings, which can differ from the agent's view under ADR-0044. A mention leaves the machine and model options open. If the agent delegates, the broker checks the requested destination and selection at that point.
