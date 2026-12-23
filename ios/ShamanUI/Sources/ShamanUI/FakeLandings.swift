#if DEBUG
  import ShamanCore

  /// Where a window's Landing stands in the fake, by the names it holds its Remotes under.
  struct FakePlace: Sendable {
    var remote: String?
    var workspace: String?
    /// How it finds a Workspace on its Remote, while it has yet to.
    var finding: FakeFinding?
    /// The Workspace it left for a Remote where none was found, whose Repository it still leaves as it is moved on.
    var left: FakeWorkspace?
    /// The Remote being asked again whether it works with the phone.
    var asking: String?
  }

  /// How a Landing that came to a Remote finds a Workspace there: one of the Repository it left first.
  struct FakeFinding: Sendable {
    var leaving: FakeWorkspace?
  }

  enum FakeFound: Sendable {
    /// Its Remote has yet to answer.
    case notYet
    /// The Workspace, or none where the reader is to choose one.
    case found(String?)
  }

  /// What the fake's phone remembers of where a Landing was last chosen to stand, by any window.
  struct FakeRemembered: Sendable {
    /// The Remotes chosen, the last first.
    var remotes: [String] = []
    /// The Workspace last chosen on each.
    var workspaces: [String: String] = [:]
    /// The Agent last chosen, the Server's own by its name; none where none has been.
    var model: FakeModels.Combination?

    mutating func choose(_ remote: String, workspace: String?) {
      remotes.removeAll { $0 == remote }
      remotes.insert(remote, at: 0)
      if let workspace {
        workspaces[remote] = workspace
      }
    }

    mutating func rename(_ remote: String, to name: String) {
      remotes = remotes.map { $0 == remote ? name : $0 }
      workspaces[name] = workspaces.removeValue(forKey: remote)
    }

    mutating func forget(_ remote: String) {
      remotes.removeAll { $0 == remote }
      workspaces[remote] = nil
    }
  }

  extension FakeFinding {
    /// The Workspace the rule every Client shares has a Landing stand in on `remote`: one of the Repository it left,
    /// the one last `chosen` there, or the one its Sessions, `sessions`, worked in last.
    func workspace(on remote: String, chosen: String?, sessions: [FakeSession]) -> String? {
      let listed = FakeWorkspace.canned.filter { $0.remote == remote && $0.unavailable == nil }
      // One whose Server can't read it is passed over, as is one that's gone.
      let chosen = listed.first { $0.name == chosen }
      if let left = leaving?.repository {
        let clones = listed.filter { $0.repository == left }
        if let same = clones.first(where: { $0.name == chosen?.name }) ?? clones.first {
          return same.name
        }
      }
      if let chosen {
        return chosen.name
      }
      return sessions.filter { session in
        session.remote == remote && listed.contains { $0.name == session.workspace }
      }.min { $0.moved < $1.moved }?.workspace
    }
  }
#endif
