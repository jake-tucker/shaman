-- What was last chosen on the Landing, for every Client of this machine: the
-- machine, the Workspace on each machine, and one Agent Selection, as one JSON
-- record that is only ever read and written whole. A record that no longer
-- decodes counts as nothing chosen.
--
-- landing_agent_selection stays beside it: that is what a Peer reads and
-- writes of this Server, and says nothing of what is remembered here.
CREATE TABLE landing_memory (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    record TEXT NOT NULL
);
