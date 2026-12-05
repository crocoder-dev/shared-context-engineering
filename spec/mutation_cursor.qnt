module mutation_cursor {
  type WorktreeId = WT0 | WT1
  type ActorKind = ClaudeCode | Codex | OpenCode | Pi
  type ScopeId = Scope0 | Scope1 | Scope2 | Scope3 | Scope4 | Scope5 | Scope6
  type TreeId = Tree0 | Tree1 | Tree2 | Tree3
  type EventId =
    | Event0
    | Event1
    | Event2
    | Event3
    | Event4
    | Event5
    | Event6
    | Event7
    | Event8
    | Event9
  type AttemptId = Attempt0 | Attempt1 | Attempt2 | Attempt3 | Attempt4 | Attempt5
  type EventKey = {
    scopeId: ScopeId,
    eventId: EventId,
  }
  type FailureKind = Healthy | SnapshotFailure

  type ScopeStatus = NeverSeen | Active | Closed | Abandoned
  type AttemptStatus = Available | Prepared | Committed | Rejected
  type Attribution =
    | IneligibleUnscoped
    | AiExclusive(ScopeId)
    | AiContended

  type Boundary =
    | Start({ scope: ScopeId, event: EventId })
    | Advance({ scope: ScopeId, event: EventId })
    | Close({ scope: ScopeId, event: EventId })
    | Flush(WorktreeId)

  type WorktreeState = {
    cursorTree: TreeId,
    revision: int,
    tainted: bool,
    failureKind: FailureKind,
    needsRebaseline: bool,
  }

  type ScopeState = {
    status: ScopeStatus,
    actorKind: ActorKind,
    worktreeId: WorktreeId,
  }

  type AttemptState = {
    status: AttemptStatus,
    boundary: Boundary,
    expectedRevision: int,
    beforeTree: TreeId,
    afterTree: TreeId,
  }

  type ProtocolStep =
    | GenesisStep
    | BoundaryStep(Boundary)
    | TaintStep
    | AbandonStep(ScopeId)
    | RecoveryStep({ observedTree: TreeId, clearedExternalTaint: bool })

  type ProtocolCheckpoint = {
    worktreeId: WorktreeId,
    revision: int,
    cursorTree: TreeId,
    needsRebaseline: bool,
    liveScopes: Set[ScopeId],
    step: ProtocolStep,
  }

  type MutationEvent = {
    worktreeId: WorktreeId,
    revision: int,
    beforeTree: TreeId,
    afterTree: TreeId,
    activeScopes: Set[ScopeId],
    tainted: bool,
    failureKind: FailureKind,
    attribution: Attribution,
    boundary: Boundary,
  }

  type DurableProtocolCheckpoint = {
    worktreeId: WorktreeId,
    worktree: WorktreeState,
    scopes: ScopeId -> ScopeState,
    processedEvents: Set[EventKey],
    mutationEvents: Set[MutationEvent],
  }

  type MbtAction =
    | MbtInit
    | MbtMutate({ worktree: WorktreeId, tree: TreeId })
    | MbtPrepare({ attempt: AttemptId, boundary: Boundary })
    | MbtCommit({ attempt: AttemptId })
    | MbtTaint({ worktree: WorktreeId })
    | MbtDatabaseFailure({ worktree: WorktreeId })
    | MbtAbandon({ scope: ScopeId })
    | MbtRecover({ worktree: WorktreeId })
    | MbtStutter

  val WORKTREES: Set[WorktreeId] = Set(WT0, WT1)
  val SCOPES: Set[ScopeId] = Set(Scope0, Scope1, Scope2, Scope3, Scope4, Scope5, Scope6)
  val TREES: Set[TreeId] = Set(Tree0, Tree1, Tree2, Tree3)
  val EVENTS: Set[EventId] = Set(
    Event0,
    Event1,
    Event2,
    Event3,
    Event4,
    Event5,
    Event6,
    Event7,
    Event8,
    Event9
  )
  val ATTEMPTS: Set[AttemptId] = Set(
    Attempt0,
    Attempt1,
    Attempt2,
    Attempt3,
    Attempt4,
    Attempt5
  )

  val VERIFY_ATTEMPTS: Set[AttemptId] = Set(Attempt0, Attempt1, Attempt2)
  val VERIFY_EVENTS: Set[EventId] = Set(Event0, Event1, Event2)
  val VERIFY_TREES: Set[TreeId] = Set(Tree0, Tree1, Tree2)
  val VERIFY_SCOPES: Set[ScopeId] = SCOPES
  val VERIFY_WORKTREES: Set[WorktreeId] = WORKTREES

  pure def scopeWorktree(scope: ScopeId): WorktreeId =
    match scope {
      | Scope0 => WT0
      | Scope1 => WT0
      | Scope2 => WT0
      | Scope3 => WT1
      | Scope4 => WT0
      | Scope5 => WT0
      | Scope6 => WT0
    }

  pure def scopeActor(scope: ScopeId): ActorKind =
    match scope {
      | Scope0 => ClaudeCode
      | Scope1 => ClaudeCode
      | Scope2 => Codex
      | Scope3 => OpenCode
      | Scope4 => Codex
      | Scope5 => OpenCode
      | Scope6 => Pi
    }

  pure def isLive(status: ScopeStatus): bool = status == Active

  pure def isTerminal(status: ScopeStatus): bool =
    status == Closed or status == Abandoned

  pure def boundaryWorktree(boundary: Boundary): WorktreeId =
    match boundary {
      | Start(data) => scopeWorktree(data.scope)
      | Advance(data) => scopeWorktree(data.scope)
      | Close(data) => scopeWorktree(data.scope)
      | Flush(worktree) => worktree
    }

  pure def boundaryScope(boundary: Boundary): ScopeId =
    match boundary {
      | Start(data) => data.scope
      | Advance(data) => data.scope
      | Close(data) => data.scope
      | Flush(_) => Scope0
    }

  pure def boundaryEvent(boundary: Boundary): EventId =
    match boundary {
      | Start(data) => data.event
      | Advance(data) => data.event
      | Close(data) => data.event
      | Flush(_) => Event0
    }

  pure def boundaryEventKey(boundary: Boundary): EventKey = {
    val scope = boundaryScope(boundary)
    {
      scopeId: scope,
      eventId: boundaryEvent(boundary),
    }
  }

  pure def isHook(boundary: Boundary): bool =
    match boundary {
      | Start(_) => true
      | Advance(_) => true
      | Close(_) => true
      | Flush(_) => false
    }

  pure def isStart(boundary: Boundary): bool =
    match boundary {
      | Start(_) => true
      | _ => false
    }

  pure def isAdvance(boundary: Boundary): bool =
    match boundary {
      | Advance(_) => true
      | _ => false
    }

  pure def isClose(boundary: Boundary): bool =
    match boundary {
      | Close(_) => true
      | _ => false
    }

  pure def isFlush(boundary: Boundary): bool =
    match boundary {
      | Flush(_) => true
      | _ => false
    }

  pure def singleScope(scopes: Set[ScopeId]): ScopeId =
    if (scopes.contains(Scope0)) {
      Scope0
    } else if (scopes.contains(Scope1)) {
      Scope1
    } else if (scopes.contains(Scope2)) {
      Scope2
    } else if (scopes.contains(Scope3)) {
      Scope3
    } else if (scopes.contains(Scope4)) {
      Scope4
    } else if (scopes.contains(Scope5)) {
      Scope5
    } else {
      Scope6
    }

  pure def liveScopesIn(scopeStates: ScopeId -> ScopeState, worktree: WorktreeId): Set[ScopeId] =
    SCOPES.filter(scope => {
      val state = scopeStates.get(scope)
      state.worktreeId == worktree and isLive(state.status)
    })

  pure def mkCheckpoint(
    worktree: WorktreeId,
    state: WorktreeState,
    scopeStates: ScopeId -> ScopeState,
    step: ProtocolStep
  ): ProtocolCheckpoint = {
    worktreeId: worktree,
    revision: state.revision,
    cursorTree: state.cursorTree,
    needsRebaseline: state.needsRebaseline,
    liveScopes: liveScopesIn(scopeStates, worktree),
    step: step,
  }

  pure def stepEndsScope(step: ProtocolStep, scope: ScopeId): bool =
    match step {
      | BoundaryStep(boundary) => isClose(boundary) and boundaryScope(boundary) == scope
      | AbandonStep(abandoned) => abandoned == scope
      | _ => false
    }

  pure def stepStartsScope(step: ProtocolStep, scope: ScopeId): bool =
    match step {
      | BoundaryStep(boundary) => isStart(boundary) and boundaryScope(boundary) == scope
      | _ => false
    }

  pure def isAbandonStep(step: ProtocolStep): bool =
    match step {
      | AbandonStep(_) => true
      | _ => false
    }

  var worktrees: WorktreeId -> WorktreeState
  var scopes: ScopeId -> ScopeState
  var worktreeTrees: WorktreeId -> TreeId
  var externalTaint: Set[WorktreeId]
  var processedEvents: Set[EventKey]
  var attempts: AttemptId -> AttemptState
  var protocolHistory: Set[ProtocolCheckpoint]
  var taintHistory: Set[DurableProtocolCheckpoint]
  var evidenceAttempts: Set[AttemptId]
  var mutationEvents: Set[MutationEvent]
  var mbtAction: MbtAction

  def liveScopesOn(worktree: WorktreeId): Set[ScopeId] = liveScopesIn(scopes, worktree)

  def predecessorsOf(checkpoint: ProtocolCheckpoint): Set[ProtocolCheckpoint] =
    protocolHistory.filter(before =>
      before.worktreeId == checkpoint.worktreeId and
      before.revision == checkpoint.revision - 1
    )

  def abandonCheckpoints: Set[ProtocolCheckpoint] =
    protocolHistory.filter(checkpoint => isAbandonStep(checkpoint.step))

  def activationsOf(scope: ScopeId): Set[ProtocolCheckpoint] =
    protocolHistory.filter(checkpoint =>
      checkpoint.liveScopes.contains(scope) and
      predecessorsOf(checkpoint).exists(before => not(before.liveScopes.contains(scope)))
    )

  def durableProtocolStateFor(worktree: WorktreeId): DurableProtocolCheckpoint = {
    worktreeId: worktree,
    worktree: worktrees.get(worktree),
    scopes: SCOPES.filter(scope => scopeWorktree(scope) == worktree).mapBy(
      scope => scopes.get(scope)
    ),
    processedEvents: processedEvents.filter(event =>
      scopeWorktree(event.scopeId) == worktree
    ),
    mutationEvents: mutationEvents.filter(event =>
      event.worktreeId == worktree
    ),
  }

  def attributionFor(worktree: WorktreeId): Attribution = {
    val state = worktrees.get(worktree)
    val live = liveScopesOn(worktree)

    if (
      state.failureKind != Healthy or
      externalTaint.contains(worktree) or
      state.needsRebaseline or
      live.size() == 0
    ) {
      IneligibleUnscoped
    } else if (live.size() == 1) {
      AiExclusive(singleScope(live))
    } else {
      AiContended
    }
  }

  pure def requiresBoundaryConfirmation(actor: ActorKind): bool =
    match actor {
      | Codex => true
      | OpenCode => true
      | Pi => true
      | ClaudeCode => false
    }

  def scopeRequiresConfirmation(scope: ScopeId): bool =
    requiresBoundaryConfirmation(scopes.get(scope).actorKind)

  pure def boundaryConfirmsScope(boundary: Boundary, scope: ScopeId): bool =
    isClose(boundary) and boundaryScope(boundary) == scope

  def hasUnconfirmedRequiredScope(live: Set[ScopeId], boundary: Boundary): bool =
    live.exists(scope =>
      scopeRequiresConfirmation(scope) and not(boundaryConfirmsScope(boundary, scope))
    )

  def boundaryClosesNeverSeenScope(boundary: Boundary): bool =
    isClose(boundary) and scopes.get(boundaryScope(boundary)).status == NeverSeen

  def attributionForBoundary(worktree: WorktreeId, boundary: Boundary): Attribution =
    if (boundaryClosesNeverSeenScope(boundary)) {
      IneligibleUnscoped
    } else if (hasUnconfirmedRequiredScope(liveScopesOn(worktree), boundary)) {
      IneligibleUnscoped
    } else {
      attributionFor(worktree)
    }

  pure def mkMutationEvent(
    worktree: WorktreeId,
    revision: int,
    beforeTree: TreeId,
    afterTree: TreeId,
    activeScopes: Set[ScopeId],
    tainted: bool,
    failureKind: FailureKind,
    attribution: Attribution,
    boundary: Boundary
  ): MutationEvent = {
    worktreeId: worktree,
    revision: revision,
    beforeTree: beforeTree,
    afterTree: afterTree,
    activeScopes: activeScopes,
    tainted: tainted,
    failureKind: failureKind,
    attribution: attribution,
    boundary: boundary,
  }

  action init: bool = {
    val initialWorktree = {
      cursorTree: Tree0,
      revision: 0,
      tainted: false,
      failureKind: Healthy,
      needsRebaseline: false,
    }
    val initialScopes = SCOPES.mapBy(scope => {
      status: NeverSeen,
      actorKind: scopeActor(scope),
      worktreeId: scopeWorktree(scope),
    })

    all {
      worktrees' = WORKTREES.mapBy(_ => initialWorktree),
      scopes' = initialScopes,
      worktreeTrees' = WORKTREES.mapBy(_ => Tree0),
      externalTaint' = Set(),
      processedEvents' = Set(),
      attempts' = ATTEMPTS.mapBy(_ => {
        status: Available,
        boundary: Flush(WT0),
        expectedRevision: 0,
        beforeTree: Tree0,
        afterTree: Tree0,
      }),
      protocolHistory' = WORKTREES.map(worktree =>
        mkCheckpoint(worktree, initialWorktree, initialScopes, GenesisStep)
      ),
      taintHistory' = Set(),
      evidenceAttempts' = Set(),
      mutationEvents' = Set(),
      mbtAction' = MbtInit,
    }
  }

  action mbtStutterAs(taken: MbtAction): bool = all {
    worktrees' = worktrees,
    scopes' = scopes,
    worktreeTrees' = worktreeTrees,
    externalTaint' = externalTaint,
    processedEvents' = processedEvents,
    attempts' = attempts,
    protocolHistory' = protocolHistory,
    taintHistory' = taintHistory,
    evidenceAttempts' = evidenceAttempts,
    mutationEvents' = mutationEvents,
    mbtAction' = taken,
  }

  action stutter: bool = mbtStutterAs(MbtStutter)

  action mutate(worktree: WorktreeId, newTree: TreeId): bool = all {
    worktrees' = worktrees,
    scopes' = scopes,
    worktreeTrees' = worktreeTrees.set(worktree, newTree),
    externalTaint' = externalTaint,
    processedEvents' = processedEvents,
    attempts' = attempts,
    protocolHistory' = protocolHistory,
    taintHistory' = taintHistory,
    evidenceAttempts' = evidenceAttempts,
    mutationEvents' = mutationEvents,
    mbtAction' = MbtMutate({ worktree: worktree, tree: newTree }),
  }

  action prepareAvailable(attempt: AttemptId, boundary: Boundary): bool = {
    val worktree = boundaryWorktree(boundary)
    val state = worktrees.get(worktree)

    all {
      worktrees' = worktrees,
      scopes' = scopes,
      worktreeTrees' = worktreeTrees,
      externalTaint' = externalTaint,
      processedEvents' = processedEvents,
      attempts' = attempts.set(attempt, {
        status: Prepared,
        boundary: boundary,
        expectedRevision: state.revision,
        beforeTree: state.cursorTree,
        afterTree: worktreeTrees.get(worktree),
      }),
      protocolHistory' = protocolHistory,
      taintHistory' = taintHistory,
      evidenceAttempts' = evidenceAttempts,
      mutationEvents' = mutationEvents,
      mbtAction' = MbtPrepare({ attempt: attempt, boundary: boundary }),
    }
  }

  action prepare(attempt: AttemptId, boundary: Boundary): bool =
    if (attempts.get(attempt).status != Available) {
      mbtStutterAs(MbtPrepare({ attempt: attempt, boundary: boundary }))
    } else {
      prepareAvailable(attempt, boundary)
    }

  action commitAttempt(attempt: AttemptId): bool = {
    val planned = attempts.get(attempt)
    val boundary = planned.boundary
    val worktree = boundaryWorktree(boundary)
    val state = worktrees.get(worktree)
    val scope = boundaryScope(boundary)
    val currentScope = scopes.get(scope)
    val fresh =
      planned.status == Prepared and
      not(externalTaint.contains(worktree)) and
      planned.expectedRevision == state.revision and
      planned.beforeTree == state.cursorTree and
      (not(isHook(boundary)) or
        not(processedEvents.contains(boundaryEventKey(boundary))))
    val observes =
      if (isStart(boundary)) {
        currentScope.status == NeverSeen
      } else if (isAdvance(boundary)) {
        isLive(currentScope.status)
      } else if (isClose(boundary)) {
        currentScope.status == NeverSeen or isLive(currentScope.status)
      } else {
        true
      }
    val accepted = fresh
    val observedChange = accepted and observes and
      planned.beforeTree != planned.afterTree
    val changed = observedChange and not(state.needsRebaseline)
    val advancesRevision = accepted and (not(isFlush(boundary)) or observedChange)
    val live = liveScopesOn(worktree)
    val attribution = attributionForBoundary(worktree, boundary)
    val emitted: Set[MutationEvent] =
      if (changed) {
        Set(mkMutationEvent(
          worktree,
          state.revision + 1,
          planned.beforeTree,
          planned.afterTree,
          live,
          state.tainted,
          state.failureKind,
          attribution,
          boundary
        ))
      } else {
        Set()
      }

    if (not(accepted)) {
      all {
        worktrees' = worktrees,
        scopes' = scopes,
        worktreeTrees' = worktreeTrees,
        externalTaint' = externalTaint,
        processedEvents' = processedEvents,
        attempts' = attempts.set(
          attempt,
          planned.with("status", if (planned.status == Prepared) Rejected else planned.status)
        ),
        protocolHistory' = protocolHistory,
        taintHistory' = taintHistory,
        evidenceAttempts' = evidenceAttempts,
        mutationEvents' = mutationEvents,
        mbtAction' = MbtCommit({ attempt: attempt }),
      }
    } else {
      val nextScopes =
        if (isStart(boundary) and currentScope.status == NeverSeen) {
          scopes.set(scope, currentScope.with("status", Active))
        } else if (
          isClose(boundary) and
          (currentScope.status == NeverSeen or isLive(currentScope.status))
        ) {
          scopes.set(scope, currentScope.with("status", Closed))
        } else {
          scopes
        }
      val nextCursor =
        if (observes and not(state.needsRebaseline)) {
          planned.afterTree
        } else {
          state.cursorTree
        }
      val nextState = state.with("cursorTree", nextCursor).with("revision", state.revision + 1)

      all {
        worktrees' = if (advancesRevision) worktrees.set(worktree, nextState) else worktrees,
        scopes' = nextScopes,
        worktreeTrees' = worktreeTrees,
        externalTaint' = externalTaint,
        processedEvents' =
          if (isHook(boundary)) {
            processedEvents.union(Set(boundaryEventKey(boundary)))
          } else {
            processedEvents
          },
        attempts' = attempts.set(attempt, planned.with("status", Committed)),
        protocolHistory' =
          if (advancesRevision) {
            protocolHistory.union(Set(
              mkCheckpoint(worktree, nextState, nextScopes, BoundaryStep(boundary))
            ))
          } else {
            protocolHistory
          },
        taintHistory' = taintHistory,
        evidenceAttempts' =
          if (changed) evidenceAttempts.union(Set(attempt)) else evidenceAttempts,
        mutationEvents' = mutationEvents.union(emitted),
        mbtAction' = MbtCommit({ attempt: attempt }),
      }
    }
  }

  action taintHealthy(worktree: WorktreeId): bool = {
    val state = worktrees.get(worktree)
    val nextState = state
      .with("revision", state.revision + 1)
      .with("tainted", true)
      .with("failureKind", SnapshotFailure)

    all {
      worktrees' = worktrees.set(worktree, nextState),
      scopes' = scopes,
      worktreeTrees' = worktreeTrees,
      externalTaint' = externalTaint,
      processedEvents' = processedEvents,
      attempts' = attempts,
      protocolHistory' = protocolHistory.union(Set(
        mkCheckpoint(worktree, nextState, scopes, TaintStep)
      )),
      taintHistory' = taintHistory,
      evidenceAttempts' = evidenceAttempts,
      mutationEvents' = mutationEvents,
      mbtAction' = MbtTaint({ worktree: worktree }),
    }
  }

  action taint(worktree: WorktreeId): bool =
    if (
      worktrees.get(worktree).failureKind != Healthy or
      externalTaint.contains(worktree)
    ) {
      mbtStutterAs(MbtTaint({ worktree: worktree }))
    } else {
      taintHealthy(worktree)
    }

  action recordDatabaseFailure(worktree: WorktreeId): bool = all {
    worktrees' = worktrees,
    scopes' = scopes,
    worktreeTrees' = worktreeTrees,
    externalTaint' = externalTaint.union(Set(worktree)),
    processedEvents' = processedEvents,
    attempts' = attempts,
    protocolHistory' = protocolHistory,
    taintHistory' = taintHistory.union(Set(durableProtocolStateFor(worktree))),
    evidenceAttempts' = evidenceAttempts,
    mutationEvents' = mutationEvents,
    mbtAction' = MbtDatabaseFailure({ worktree: worktree }),
  }

  action databaseFailure(worktree: WorktreeId): bool =
    if (externalTaint.contains(worktree)) {
      mbtStutterAs(MbtDatabaseFailure({ worktree: worktree }))
    } else {
      recordDatabaseFailure(worktree)
    }

  action abandonLiveScope(scope: ScopeId): bool = {
    val oldScope = scopes.get(scope)
    val worktree = oldScope.worktreeId
    val state = worktrees.get(worktree)
    val nextState = state
      .with("revision", state.revision + 1)
      .with("needsRebaseline", true)
    val nextScopes = scopes.set(scope, oldScope.with("status", Abandoned))

    all {
      worktrees' = worktrees.set(worktree, nextState),
      scopes' = nextScopes,
      worktreeTrees' = worktreeTrees,
      externalTaint' = externalTaint,
      processedEvents' = processedEvents,
      attempts' = attempts,
      protocolHistory' = protocolHistory.union(Set(
        mkCheckpoint(worktree, nextState, nextScopes, AbandonStep(scope))
      )),
      taintHistory' = taintHistory,
      evidenceAttempts' = evidenceAttempts,
      mutationEvents' = mutationEvents,
      mbtAction' = MbtAbandon({ scope: scope }),
    }
  }

  action abandon(scope: ScopeId): bool = {
    val oldScope = scopes.get(scope)

    if (
      not(isLive(oldScope.status)) or
      externalTaint.contains(oldScope.worktreeId)
    ) {
      mbtStutterAs(MbtAbandon({ scope: scope }))
    } else {
      abandonLiveScope(scope)
    }
  }

  action recoverNeeded(worktree: WorktreeId): bool = {
    val state = worktrees.get(worktree)
    val observedTree = worktreeTrees.get(worktree)
    val nextState = {
      cursorTree: observedTree,
      revision: state.revision + 1,
      tainted: false,
      failureKind: Healthy,
      needsRebaseline: false,
    }
    val step = RecoveryStep({
      observedTree: observedTree,
      clearedExternalTaint: externalTaint.contains(worktree),
    })

    all {
      worktrees' = worktrees.set(worktree, nextState),
      scopes' = scopes,
      worktreeTrees' = worktreeTrees,
      externalTaint' = externalTaint.exclude(Set(worktree)),
      processedEvents' = processedEvents,
      attempts' = attempts,
      protocolHistory' = protocolHistory.union(Set(
        mkCheckpoint(worktree, nextState, scopes, step)
      )),
      taintHistory' = taintHistory,
      evidenceAttempts' = evidenceAttempts,
      mutationEvents' = mutationEvents,
      mbtAction' = MbtRecover({ worktree: worktree }),
    }
  }

  action recover(worktree: WorktreeId): bool = {
    val state = worktrees.get(worktree)

    if (
      state.failureKind == Healthy and
      not(externalTaint.contains(worktree)) and
      not(state.needsRebaseline)
    ) {
      mbtStutterAs(MbtRecover({ worktree: worktree }))
    } else {
      recoverNeeded(worktree)
    }
  }

  action randomMutate: bool = {
    nondet worktree = WORKTREES.oneOf()
    nondet tree = TREES.oneOf()
    mutate(worktree, tree)
  }

  action randomPrepare: bool = {
    nondet attempt = ATTEMPTS.oneOf()
    nondet scope = SCOPES.oneOf()
    nondet event = EVENTS.oneOf()
    any {
      prepare(attempt, Start({ scope: scope, event: event })),
      prepare(attempt, Advance({ scope: scope, event: event })),
      prepare(attempt, Close({ scope: scope, event: event })),
      prepare(attempt, Flush(WT0)),
      prepare(attempt, Flush(WT1)),
    }
  }

  action randomCommit: bool = {
    nondet attempt = ATTEMPTS.oneOf()
    commitAttempt(attempt)
  }

  action randomTaint: bool = {
    nondet worktree = WORKTREES.oneOf()
    taint(worktree)
  }

  action randomRecover: bool = {
    nondet worktree = WORKTREES.oneOf()
    recover(worktree)
  }

  action randomDatabaseFailure: bool = {
    nondet worktree = WORKTREES.oneOf()
    databaseFailure(worktree)
  }

  action randomAbandon: bool = {
    nondet scope = SCOPES.oneOf()
    abandon(scope)
  }

  action verifyMutate: bool = {
    nondet worktree = VERIFY_WORKTREES.oneOf()
    nondet tree = VERIFY_TREES.oneOf()

    all {
      tree != worktreeTrees.get(worktree),
      mutate(worktree, tree),
    }
  }

  action verifyPrepareHook: bool = {
    nondet attempt = VERIFY_ATTEMPTS.oneOf()
    nondet scope = VERIFY_SCOPES.oneOf()
    nondet event = VERIFY_EVENTS.oneOf()

    all {
      attempts.get(attempt).status == Available,
      any {
        prepareAvailable(attempt, Start({ scope: scope, event: event })),
        prepareAvailable(attempt, Advance({ scope: scope, event: event })),
        prepareAvailable(attempt, Close({ scope: scope, event: event })),
      },
    }
  }

  action verifyPrepareFlush: bool = {
    nondet attempt = VERIFY_ATTEMPTS.oneOf()
    nondet worktree = VERIFY_WORKTREES.oneOf()

    all {
      attempts.get(attempt).status == Available,
      prepareAvailable(attempt, Flush(worktree)),
    }
  }

  action verifyCommit: bool = {
    nondet attempt = VERIFY_ATTEMPTS.oneOf()

    all {
      attempts.get(attempt).status == Prepared,
      commitAttempt(attempt),
    }
  }

  action verifyTaint: bool = {
    nondet worktree = VERIFY_WORKTREES.oneOf()
    val state = worktrees.get(worktree)

    all {
      state.failureKind == Healthy,
      not(externalTaint.contains(worktree)),
      taintHealthy(worktree),
    }
  }

  action verifyRecover: bool = {
    nondet worktree = VERIFY_WORKTREES.oneOf()
    val state = worktrees.get(worktree)

    all {
      state.failureKind != Healthy or
        externalTaint.contains(worktree) or
        state.needsRebaseline,
      recoverNeeded(worktree),
    }
  }

  action verifyDatabaseFailure: bool = {
    nondet worktree = VERIFY_WORKTREES.oneOf()

    all {
      not(externalTaint.contains(worktree)),
      recordDatabaseFailure(worktree),
    }
  }

  action verifyAbandon: bool = {
    nondet scope = VERIFY_SCOPES.oneOf()
    val state = scopes.get(scope)

    all {
      isLive(state.status),
      not(externalTaint.contains(state.worktreeId)),
      abandonLiveScope(scope),
    }
  }

  action verifyStep: bool = any {
    verifyMutate,
    verifyPrepareHook,
    verifyPrepareFlush,
    verifyCommit,
    verifyTaint,
    verifyRecover,
    verifyDatabaseFailure,
    verifyAbandon,
  }

  action step: bool = any {
    randomMutate,
    randomPrepare,
    randomCommit,
    randomTaint,
    randomRecover,
    randomDatabaseFailure,
    randomAbandon,
    stutter,
  }

  val CursorRevisionConsistent = WORKTREES.forall(worktree => {
    worktrees.get(worktree).revision >= 0
  })

  val FailureKindMatchesTaint = WORKTREES.forall(worktree => {
    worktrees.get(worktree).tainted ==
      (worktrees.get(worktree).failureKind != Healthy)
  })

  val TerminalScopesStayTerminal = protocolHistory.forall(checkpoint =>
    SCOPES.forall(scope =>
      stepEndsScope(checkpoint.step, scope) implies isTerminal(scopes.get(scope).status)
    )
  )

  val DatabaseFailureDoesNotMutateDurableProtocolState =
    externalTaint.forall(worktree =>
      taintHistory.contains(durableProtocolStateFor(worktree))
    )

  val ExternalTaintNeverStrengthensAttribution = WORKTREES.forall(worktree => {
    externalTaint.contains(worktree) implies
      attributionFor(worktree) == IneligibleUnscoped
  })

  val RecoveryClearsExternalTaintOnlyAfterBaseline =
    protocolHistory.forall(checkpoint =>
      match checkpoint.step {
        | RecoveryStep(recovery) =>
          recovery.clearedExternalTaint implies
            checkpoint.cursorTree == recovery.observedTree and
            not(checkpoint.needsRebaseline)
        | _ => true
      }
    )

  val ScopeActorIdentityIsStable = SCOPES.forall(scope => {
    scopes.get(scope).actorKind == scopeActor(scope)
  })

  val ScopeStartedAtMostOnce = SCOPES.forall(scope => {
    activationsOf(scope).size() <= 1
  })

  val NoNoopMutationEvents = mutationEvents.forall(event => {
    event.beforeTree != event.afterTree
  })

  val MutationEventsHavePositiveRevision = mutationEvents.forall(event => {
    event.revision > 0
  })

  val MutationEventUniquePerWorktreeRevision = mutationEvents.forall(left => {
    mutationEvents.forall(right => {
      (left.worktreeId == right.worktreeId and left.revision == right.revision)
      implies left == right
    })
  })

  val ProtocolHistoryUniquePerWorktreeRevision = protocolHistory.forall(left => {
    protocolHistory.forall(right => {
      (left.worktreeId == right.worktreeId and left.revision == right.revision)
      implies left == right
    })
  })

  val ProtocolHistoryIsContiguous = protocolHistory.forall(checkpoint =>
    if (checkpoint.revision == 0) {
      checkpoint.step == GenesisStep
    } else {
      checkpoint.revision > 0 and predecessorsOf(checkpoint).size() > 0
    }
  )

  val ProtocolHistoryHasCurrentState = WORKTREES.forall(worktree => {
    protocolHistory.exists(checkpoint =>
      checkpoint.worktreeId == worktree and
      checkpoint.revision == worktrees.get(worktree).revision and
      checkpoint.cursorTree == worktrees.get(worktree).cursorTree and
      checkpoint.needsRebaseline == worktrees.get(worktree).needsRebaseline and
      checkpoint.liveScopes == liveScopesOn(worktree)
    )
  })

  val LiveScopesChangeOnlyThroughOwnTransition = protocolHistory.forall(after =>
    predecessorsOf(after).forall(before =>
      before.liveScopes.exclude(after.liveScopes).forall(scope =>
        stepEndsScope(after.step, scope)
      ) and
      after.liveScopes.exclude(before.liveScopes).forall(scope =>
        stepStartsScope(after.step, scope)
      )
    )
  )

  val AbandonCreatesRebaselineRequirement = protocolHistory.forall(checkpoint =>
    match checkpoint.step {
      | AbandonStep(scope) =>
        checkpoint.needsRebaseline and
        not(checkpoint.liveScopes.contains(scope)) and
        scopes.get(scope).status == Abandoned and
        predecessorsOf(checkpoint).forall(before =>
          before.cursorTree == checkpoint.cursorTree and
          before.liveScopes.contains(scope)
        )
      | _ => true
    }
  )

  val AbandonedScopesWereExplicitlyAbandoned = SCOPES.forall(scope =>
    scopes.get(scope).status == Abandoned implies
      protocolHistory.exists(checkpoint => checkpoint.step == AbandonStep(scope))
  )

  val MutationFailureKindMatchesTaint = mutationEvents.forall(event => {
    event.tainted == (event.failureKind != Healthy)
  })

  val MutationEventsCrossOnlyTrustworthyProtocolStates =
    mutationEvents.forall(event =>
      protocolHistory.exists(after =>
        after.worktreeId == event.worktreeId and
        after.revision == event.revision and
        after.step == BoundaryStep(event.boundary) and
        after.cursorTree == event.afterTree and
        not(after.needsRebaseline) and
        predecessorsOf(after).exists(before =>
          before.cursorTree == event.beforeTree and
          not(before.needsRebaseline) and
          before.liveScopes == event.activeScopes
        )
      )
    )

  val NeedsRebaselineSuppressesAttribution = WORKTREES.forall(worktree => {
    worktrees.get(worktree).needsRebaseline implies
      attributionFor(worktree) == IneligibleUnscoped
  })

  def isCloseFromNeverSeenEvent(event: MutationEvent): bool =
    isClose(event.boundary) and
    protocolHistory.exists(before =>
      before.worktreeId == event.worktreeId and
      before.revision == event.revision - 1 and
      not(before.liveScopes.contains(boundaryScope(event.boundary)))
    )

  val AttributionMatchesObservedScopes = mutationEvents.forall(event =>
    protocolHistory.exists(before => {
      val observed = before.liveScopes

      and {
        before.worktreeId == event.worktreeId,
        before.revision == event.revision - 1,
        if (isClose(event.boundary) and not(observed.contains(boundaryScope(event.boundary)))) {
          event.attribution == IneligibleUnscoped
        } else if (event.failureKind != Healthy) {
          event.attribution == IneligibleUnscoped
        } else if (observed.size() == 0) {
          event.attribution == IneligibleUnscoped
        } else if (hasUnconfirmedRequiredScope(observed, event.boundary)) {
          event.attribution == IneligibleUnscoped
        } else if (observed.size() == 1) {
          match event.attribution {
            | AiExclusive(scope) => observed.contains(scope)
            | _ => false
          }
        } else {
          event.attribution == AiContended
        },
      }
    })
  )

  val AiExclusiveRequiresExactlyOneActiveScope = mutationEvents.forall(event => {
    match event.attribution {
      | AiExclusive(scope) =>
        event.failureKind == Healthy and
        event.activeScopes.size() == 1 and
        event.activeScopes.contains(scope)
      | _ => true
    }
  })

  val AiContendedRequiresMultipleActiveScopes = mutationEvents.forall(event => {
    event.attribution == AiContended implies event.activeScopes.size() >= 2
  })

  pure def isPositiveAttribution(attribution: Attribution): bool =
    match attribution {
      | IneligibleUnscoped => false
      | AiExclusive(_) => true
      | AiContended => true
    }

  val NoPositiveAttributionWithUnconfirmedRequiredScope =
    mutationEvents.forall(event =>
      isPositiveAttribution(event.attribution) implies
        not(hasUnconfirmedRequiredScope(event.activeScopes, event.boundary))
    )

  val UnconfirmedRequiredScopeBlocksCrossHarnessAttribution =
    mutationEvents.forall(event => {
      val liveRequired = event.activeScopes.filter(scope => scopeRequiresConfirmation(scope))
      val confirmsSome = liveRequired.exists(scope =>
        boundaryConfirmsScope(event.boundary, scope)
      )

      (liveRequired.size() > 0 and not(confirmsSome)) implies
        event.attribution == IneligibleUnscoped
    })

  val MultipleLiveRequiredScopesSuppressPositiveAttribution =
    mutationEvents.forall(event => {
      val liveRequired = event.activeScopes.filter(scope => scopeRequiresConfirmation(scope))

      liveRequired.size() >= 2 implies event.attribution == IneligibleUnscoped
    })

  val CloseFromNeverSeenNeverGetsPositiveAttribution =
    mutationEvents.forall(event =>
      isCloseFromNeverSeenEvent(event) implies
        event.attribution == IneligibleUnscoped
    )

  val RejectedAttemptsDoNotCommitEvidence = ATTEMPTS.forall(id => {
    attempts.get(id).status != Rejected or not(evidenceAttempts.contains(id))
  })

  val HasExclusiveEvidence = mutationEvents.exists(event => {
    match event.attribution {
      | AiExclusive(_) => true
      | _ => false
    }
  })

  val HasContendedEvidence = mutationEvents.exists(event => {
    event.attribution == AiContended
  })

  val HasUnscopedEvidence = mutationEvents.exists(event => {
    event.attribution == IneligibleUnscoped
  })

  val HasCodexConfirmedExclusiveEvidence = mutationEvents.exists(event =>
    isClose(event.boundary) and
    scopes.get(boundaryScope(event.boundary)).actorKind == Codex and
    event.attribution == AiExclusive(boundaryScope(event.boundary))
  )

  val HasCodexConfirmedContendedEvidence = mutationEvents.exists(event =>
    isClose(event.boundary) and
    scopes.get(boundaryScope(event.boundary)).actorKind == Codex and
    event.attribution == AiContended
  )

  val HasOpenCodeConfirmedExclusiveEvidence = mutationEvents.exists(event =>
    isClose(event.boundary) and
    scopes.get(boundaryScope(event.boundary)).actorKind == OpenCode and
    event.attribution == AiExclusive(boundaryScope(event.boundary))
  )

  val HasOpenCodeConfirmedContendedEvidence = mutationEvents.exists(event =>
    isClose(event.boundary) and
    scopes.get(boundaryScope(event.boundary)).actorKind == OpenCode and
    event.attribution == AiContended
  )

  val HasPiConfirmedExclusiveEvidence = mutationEvents.exists(event =>
    isClose(event.boundary) and
    scopes.get(boundaryScope(event.boundary)).actorKind == Pi and
    event.attribution == AiExclusive(boundaryScope(event.boundary))
  )

  val HasPiConfirmedContendedEvidence = mutationEvents.exists(event =>
    isClose(event.boundary) and
    scopes.get(boundaryScope(event.boundary)).actorKind == Pi and
    event.attribution == AiContended
  )

  val HasUnconfirmedRequiredScopeSuppressedEvidence = mutationEvents.exists(event =>
    hasUnconfirmedRequiredScope(event.activeScopes, event.boundary) and
    event.activeScopes.size() >= 1 and
    event.attribution == IneligibleUnscoped
  )

  val HasRejectedAttempt = ATTEMPTS.exists(id => {
    attempts.get(id).status == Rejected
  })

  val SafetyCore = and {
    CursorRevisionConsistent,
    FailureKindMatchesTaint,
    TerminalScopesStayTerminal,
    ScopeActorIdentityIsStable,
    ScopeStartedAtMostOnce,
    NoNoopMutationEvents,
    MutationEventsHavePositiveRevision,
    MutationFailureKindMatchesTaint,
    DatabaseFailureDoesNotMutateDurableProtocolState,
    ExternalTaintNeverStrengthensAttribution,
    NeedsRebaselineSuppressesAttribution,
    RejectedAttemptsDoNotCommitEvidence,
  }

  val SafetyHistory = and {
    MutationEventUniquePerWorktreeRevision,
    ProtocolHistoryUniquePerWorktreeRevision,
    ProtocolHistoryIsContiguous,
    ProtocolHistoryHasCurrentState,
    LiveScopesChangeOnlyThroughOwnTransition,
    AbandonCreatesRebaselineRequirement,
    AbandonedScopesWereExplicitlyAbandoned,
    MutationEventsCrossOnlyTrustworthyProtocolStates,
    RecoveryClearsExternalTaintOnlyAfterBaseline,
  }

  val SafetyAttribution = and {
    AttributionMatchesObservedScopes,
    AiExclusiveRequiresExactlyOneActiveScope,
    AiContendedRequiresMultipleActiveScopes,
    NoPositiveAttributionWithUnconfirmedRequiredScope,
    UnconfirmedRequiredScopeBlocksCrossHarnessAttribution,
    MultipleLiveRequiredScopesSuppressPositiveAttribution,
    CloseFromNeverSeenNeverGetsPositiveAttribution,
  }

  val Safety = and {
    SafetyCore,
    SafetyHistory,
    SafetyAttribution,
  }

  run testStartObservesBeforeActivation =
    init
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .expect(worktrees.get(WT0).cursorTree == Tree1)
      .expect(scopes.get(Scope0).status == Active)
      .expect(mutationEvents.size() == 1)
      .expect(
        mutationEvents.forall(event =>
          event.attribution == IneligibleUnscoped
        )
      )
      .expect(Safety)

  run testCloseObservesBeforeDeactivation =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt1, Close({ scope: Scope0, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .expect(scopes.get(Scope0).status == Closed)
      .expect(worktrees.get(WT0).cursorTree == Tree1)
      .expect(
        mutationEvents.exists(event =>
          event.attribution == AiExclusive(Scope0)
        )
      )
      .expect(Safety)

  run testContendedIntervalsRemainAiContended =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope1, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Flush(WT0)))
      .then(commitAttempt(Attempt2))
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.attribution == AiContended
        )
      )
      .expect(Safety)

  run testNoChangeHookReplayCannotStealFutureChange =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Advance({ scope: Scope0, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Advance({ scope: Scope0, event: Event1 })))
      .then(commitAttempt(Attempt2))
      .expect(worktrees.get(WT0).cursorTree == Tree0)
      .expect(mutationEvents.size() == 0)
      .expect(processedEvents.contains(boundaryEventKey(Advance({
        scope: Scope0,
        event: Event1,
      }))))
      .expect(Safety)

  run testConcurrentObservationsHaveOneWinner =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt1, Advance({ scope: Scope0, event: Event1 })))
      .then(prepare(Attempt2, Advance({ scope: Scope0, event: Event2 })))
      .then(commitAttempt(Attempt1))
      .then(commitAttempt(Attempt2))
      .expect(worktrees.get(WT0).cursorTree == Tree1)
      .expect(mutationEvents.size() == 1)
      .expect(attempts.get(Attempt2).status == Rejected)
      .expect(Safety)

  run testScopeChangeInvalidatesExclusivePlan =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt1, Advance({ scope: Scope0, event: Event1 })))
      .then(prepare(Attempt2, Start({ scope: Scope2, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .then(commitAttempt(Attempt1))
      .expect(attempts.get(Attempt1).status == Rejected)
      .expect(
        mutationEvents.exists(event =>
          event.beforeTree == Tree0 and
          event.afterTree == Tree1 and
          event.attribution == AiExclusive(Scope0)
        )
      )
      .expect(mutationEvents.size() == 1)
      .expect(Safety)

  run testTaintOnlyWeakensAttribution =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(taint(WT0))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt1, Advance({ scope: Scope0, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.attribution == IneligibleUnscoped
        )
      )
      .expect(Safety)

  run testRecoveryEstablishesBaseline =
    init
      .then(taint(WT0))
      .then(mutate(WT0, Tree1))
      .then(recover(WT0))
      .expect(worktrees.get(WT0).cursorTree == Tree1)
      .expect(not(worktrees.get(WT0).tainted))
      .expect(mutationEvents.size() == 0)
      .expect(Safety)

  run testContentionDoesNotUpgradeAfterRecovery =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope1, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Flush(WT0)))
      .then(commitAttempt(Attempt2))
      .then(prepare(Attempt3, Close({ scope: Scope1, event: Event2 })))
      .then(commitAttempt(Attempt3))
      .then(mutate(WT0, Tree2))
      .then(prepare(Attempt4, Close({ scope: Scope0, event: Event3 })))
      .then(commitAttempt(Attempt4))
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.attribution == AiContended
        )
      )
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree2 and
          event.attribution == AiExclusive(Scope0)
        )
      )
      .expect(Safety)

  run testTaintInvalidatesPreparedObservation =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt1, Advance({ scope: Scope0, event: Event1 })))
      .then(taint(WT0))
      .then(commitAttempt(Attempt1))
      .expect(attempts.get(Attempt1).status == Rejected)
      .expect(worktrees.get(WT0).cursorTree == Tree0)
      .expect(mutationEvents.size() == 0)
      .expect(Safety)

  run testClosedScopeCannotReactivate =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Close({ scope: Scope0, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Start({ scope: Scope0, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .expect(scopes.get(Scope0).status == Closed)
      .expect(worktrees.get(WT0).cursorTree == Tree0)
      .expect(mutationEvents.size() == 0)
      .expect(Safety)

  run testSnapshotTaintRecoveryPreservesLiveScopes =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(taint(WT0))
      .then(mutate(WT0, Tree1))
      .then(recover(WT0))
      .expect(scopes.get(Scope0).status == Active)
      .expect(worktrees.get(WT0).cursorTree == Tree1)
      .expect(mutationEvents.size() == 0)
      .then(prepare(Attempt1, Start({ scope: Scope1, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree2))
      .then(prepare(Attempt2, Advance({ scope: Scope1, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree2 and
          event.attribution == AiContended
        )
      )
      .expect(Safety)

  run testMultipleActiveScopesRemainContended =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope1, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Flush(WT0)))
      .then(commitAttempt(Attempt2))
      .then(prepare(Attempt3, Close({ scope: Scope1, event: Event2 })))
      .then(commitAttempt(Attempt3))
      .then(mutate(WT0, Tree2))
      .then(prepare(Attempt4, Flush(WT0)))
      .then(commitAttempt(Attempt4))
      .expect(scopes.get(Scope0).status == Active)
      .expect(scopes.get(Scope1).status == Closed)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.attribution == AiContended
        )
      )
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree2 and
          event.attribution == AiExclusive(Scope0)
        )
      )
      .expect(Safety)

  run testDatabaseFailureDoesNotMutateDurableState =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(mutate(WT0, Tree1))
      .then(databaseFailure(WT0))
      .expect(worktrees.get(WT0).cursorTree == Tree0)
      .expect(worktrees.get(WT0).revision == 1)
      .expect(worktreeTrees.get(WT0) == Tree1)
      .expect(scopes.get(Scope0).status == Active)
      .expect(processedEvents.contains(boundaryEventKey(Start({
        scope: Scope0,
        event: Event0,
      }))))
      .expect(mutationEvents.size() == 0)
      .expect(evidenceAttempts.size() == 0)
      .expect(externalTaint.contains(WT0))
      .expect(Safety)

  run testAbandonDisabledDuringExternalTaint =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(databaseFailure(WT0))
      .then(abandon(Scope0))
      .expect(worktrees.get(WT0).revision == 1)
      .expect(not(worktrees.get(WT0).needsRebaseline))
      .expect(scopes.get(Scope0).status == Active)
      .expect(abandonCheckpoints.size() == 0)
      .expect(externalTaint.contains(WT0))
      .expect(taintHistory.contains(durableProtocolStateFor(WT0)))
      .expect(Safety)

  run testExternalTaintRecoveryPreservesScopeAndBaselines =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(mutate(WT0, Tree2))
      .then(databaseFailure(WT0))
      .then(recover(WT0))
      .expect(worktrees.get(WT0).cursorTree == Tree2)
      .expect(not(externalTaint.contains(WT0)))
      .expect(protocolHistory.exists(checkpoint =>
        checkpoint.worktreeId == WT0 and
        checkpoint.revision == worktrees.get(WT0).revision and
        checkpoint.step == RecoveryStep({ observedTree: Tree2, clearedExternalTaint: true }) and
        checkpoint.liveScopes == Set(Scope0)
      ))
      .expect(scopes.get(Scope0).status == Active)
      .expect(mutationEvents.size() == 0)
      .expect(evidenceAttempts.size() == 0)
      .expect(Safety)

  run testReplayedStartRecoveryKeepsOverlappingScopeContended =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(databaseFailure(WT0))
      .then(mutate(WT0, Tree1))
      .then(recover(WT0))
      .then(prepare(Attempt1, Start({ scope: Scope1, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .expect(scopes.get(Scope0).status == Active)
      .expect(scopes.get(Scope1).status == Active)
      .expect(mutationEvents.size() == 0)
      .then(mutate(WT0, Tree2))
      .then(prepare(Attempt2, Advance({ scope: Scope1, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree2 and
          event.activeScopes == Set(Scope0, Scope1) and
          event.attribution == AiContended
        )
      )
      .expect(Safety)

  run testStandaloneAbandonmentRequiresRebaseline =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope1, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(abandon(Scope0))
      .expect(worktrees.get(WT0).cursorTree == Tree0)
      .expect(worktrees.get(WT0).needsRebaseline)
      .expect(mutationEvents.size() == 0)
      .expect(protocolHistory.exists(checkpoint =>
        checkpoint.worktreeId == WT0 and
        checkpoint.step == AbandonStep(Scope0) and
        checkpoint.revision == worktrees.get(WT0).revision and
        checkpoint.cursorTree == Tree0 and
        checkpoint.liveScopes == Set(Scope1)
      ))
      .then(prepare(Attempt2, Flush(WT0)))
      .then(commitAttempt(Attempt2))
      .expect(worktrees.get(WT0).cursorTree == Tree0)
      .expect(worktrees.get(WT0).needsRebaseline)
      .expect(mutationEvents.size() == 0)
      .then(recover(WT0))
      .expect(worktrees.get(WT0).cursorTree == Tree1)
      .expect(not(worktrees.get(WT0).needsRebaseline))
      .expect(scopes.get(Scope1).status == Active)
      .then(mutate(WT0, Tree2))
      .then(prepare(Attempt3, Flush(WT0)))
      .then(commitAttempt(Attempt3))
      .expect(
        mutationEvents.exists(event =>
          event.beforeTree == Tree1 and
          event.afterTree == Tree2 and
          event.attribution == AiExclusive(Scope1)
        )
      )
      .expect(Safety)

  run testStandaloneAbandonmentRejectsPreparedObservation =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope2, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Flush(WT0)))
      .then(abandon(Scope0))
      .then(commitAttempt(Attempt2))
      .expect(attempts.get(Attempt2).status == Rejected)
      .expect(worktrees.get(WT0).cursorTree == Tree0)
      .expect(worktrees.get(WT0).needsRebaseline)
      .expect(mutationEvents.size() == 0)
      .expect(Safety)

  run testAbandonedScopeCannotReactivate =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(abandon(Scope0))
      .then(prepare(Attempt1, Start({ scope: Scope0, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .expect(scopes.get(Scope0).status == Abandoned)
      .expect(activationsOf(Scope0).size() == 1)
      .expect(abandonCheckpoints.size() == 1)
      .expect(Safety)

  run testSameActorStartKeepsExistingScopeContended =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope1, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Flush(WT0)))
      .then(commitAttempt(Attempt2))
      .expect(scopes.get(Scope0).status == Active)
      .expect(scopes.get(Scope1).status == Active)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes.size() == 2 and
          event.attribution == AiContended
        )
      )
      .expect(Safety)

  run testDifferentActorStartKeepsExistingScope =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope2, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .expect(scopes.get(Scope0).status == Active)
      .expect(scopes.get(Scope2).status == Active)
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Close({ scope: Scope2, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope0, Scope2) and
          event.attribution == AiContended
        )
      )
      .expect(HasCodexConfirmedContendedEvidence)
      .expect(Safety)

  run testUnconfirmedCodexScopeBlocksCrossHarnessContention =
    init
      .then(prepare(Attempt0, Start({ scope: Scope2, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope0, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Advance({ scope: Scope0, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .expect(scopes.get(Scope2).status == Active)
      .expect(scopes.get(Scope0).status == Active)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope0, Scope2) and
          event.attribution == IneligibleUnscoped
        )
      )
      .expect(HasUnconfirmedRequiredScopeSuppressedEvidence)
      .expect(Safety)

  run testUnconfirmedCodexScopeBlocksExclusiveAttribution =
    init
      .then(prepare(Attempt0, Start({ scope: Scope2, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt1, Advance({ scope: Scope2, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope2) and
          event.attribution == IneligibleUnscoped
        )
      )
      .expect(Safety)

  run testFlushDoesNotConfirmCodexScope =
    init
      .then(prepare(Attempt0, Start({ scope: Scope2, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt1, Flush(WT0)))
      .then(commitAttempt(Attempt1))
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope2) and
          event.attribution == IneligibleUnscoped
        )
      )
      .expect(Safety)

  run testCodexCloseConfirmsExclusiveAttribution =
    init
      .then(prepare(Attempt0, Start({ scope: Scope2, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt1, Close({ scope: Scope2, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .expect(scopes.get(Scope2).status == Closed)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope2) and
          event.attribution == AiExclusive(Scope2)
        )
      )
      .expect(HasCodexConfirmedExclusiveEvidence)
      .expect(Safety)

  run testCloseFromNeverSeenNeverGetsPositiveAttribution =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt1, Close({ scope: Scope2, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .expect(scopes.get(Scope0).status == Active)
      .expect(scopes.get(Scope2).status == Closed)
      .expect(worktrees.get(WT0).cursorTree == Tree1)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope0) and
          event.boundary == Close({ scope: Scope2, event: Event1 }) and
          event.attribution == IneligibleUnscoped
        )
      )
      .expect(
        not(mutationEvents.exists(event => event.attribution == AiExclusive(Scope0)))
      )
      .expect(Safety)

  run testSecondLiveCodexScopeSuppressesConfirmedCodexClose =
    init
      .then(prepare(Attempt0, Start({ scope: Scope2, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope4, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Close({ scope: Scope2, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .expect(scopes.get(Scope4).status == Active)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope2, Scope4) and
          event.attribution == IneligibleUnscoped
        )
      )
      .expect(Safety)

  run testTerminalCodexScopeDoesNotSuppressAttribution =
    init
      .then(prepare(Attempt0, Start({ scope: Scope2, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Close({ scope: Scope2, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(prepare(Attempt2, Start({ scope: Scope0, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt3, Advance({ scope: Scope0, event: Event3 })))
      .then(commitAttempt(Attempt3))
      .expect(scopes.get(Scope2).status == Closed)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope0) and
          event.attribution == AiExclusive(Scope0)
        )
      )
      .expect(Safety)

  run testOpenCodeCloseConfirmsExclusiveAttribution =
    init
      .then(prepare(Attempt0, Start({ scope: Scope5, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt1, Close({ scope: Scope5, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .expect(scopes.get(Scope5).status == Closed)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope5) and
          event.attribution == AiExclusive(Scope5)
        )
      )
      .expect(HasOpenCodeConfirmedExclusiveEvidence)
      .expect(Safety)

  run testOpenCodeCloseConfirmsContendedAttribution =
    init
      .then(prepare(Attempt0, Start({ scope: Scope5, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope0, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Close({ scope: Scope5, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .expect(scopes.get(Scope0).status == Active)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope0, Scope5) and
          event.attribution == AiContended
        )
      )
      .expect(HasOpenCodeConfirmedContendedEvidence)
      .expect(Safety)

  run testUnconfirmedOpenCodeScopeBlocksCrossHarnessAttribution =
    init
      .then(prepare(Attempt0, Start({ scope: Scope5, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope0, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Advance({ scope: Scope0, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .expect(scopes.get(Scope5).status == Active)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope0, Scope5) and
          event.attribution == IneligibleUnscoped
        )
      )
      .expect(HasUnconfirmedRequiredScopeSuppressedEvidence)
      .expect(Safety)

  run testOpenCodeAndCodexScopesStayMutuallyUnconfirmedAtEitherClose =
    init
      .then(prepare(Attempt0, Start({ scope: Scope5, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope2, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Close({ scope: Scope5, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .expect(scopes.get(Scope2).status == Active)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope2, Scope5) and
          event.attribution == IneligibleUnscoped
        )
      )
      .expect(Safety)

  run testUnconfirmedPiScopeBlocksCrossHarnessAttribution =
    init
      .then(prepare(Attempt0, Start({ scope: Scope6, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope0, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Advance({ scope: Scope0, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .expect(scopes.get(Scope6).status == Active)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope0, Scope6) and
          event.attribution == IneligibleUnscoped
        )
      )
      .expect(HasUnconfirmedRequiredScopeSuppressedEvidence)
      .expect(Safety)

  run testPiCloseConfirmsExclusiveAttribution =
    init
      .then(prepare(Attempt0, Start({ scope: Scope6, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt1, Close({ scope: Scope6, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .expect(scopes.get(Scope6).status == Closed)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope6) and
          event.attribution == AiExclusive(Scope6)
        )
      )
      .expect(HasPiConfirmedExclusiveEvidence)
      .expect(Safety)

  run testPiCloseConfirmsContendedAttribution =
    init
      .then(prepare(Attempt0, Start({ scope: Scope6, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope0, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Close({ scope: Scope6, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .expect(scopes.get(Scope0).status == Active)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope0, Scope6) and
          event.attribution == AiContended
        )
      )
      .expect(HasPiConfirmedContendedEvidence)
      .expect(Safety)

  run testPiAndCodexScopesStayMutuallyUnconfirmedAtEitherClose =
    init
      .then(prepare(Attempt0, Start({ scope: Scope6, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope2, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Close({ scope: Scope6, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .expect(scopes.get(Scope2).status == Active)
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope2, Scope6) and
          event.attribution == IneligibleUnscoped
        )
      )
      .expect(Safety)

  run testFlushDoesNotConfirmOpenCodeScope =
    init
      .then(prepare(Attempt0, Start({ scope: Scope5, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt1, Flush(WT0)))
      .then(commitAttempt(Attempt1))
      .expect(
        mutationEvents.exists(event =>
          event.afterTree == Tree1 and
          event.activeScopes == Set(Scope5) and
          event.attribution == IneligibleUnscoped
        )
      )
      .expect(Safety)

  run testDifferentWorktreesAreIndependent =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope3, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Advance({ scope: Scope0, event: Event2 })))
      .then(commitAttempt(Attempt2))
      .expect(scopes.get(Scope0).status == Active)
      .expect(scopes.get(Scope3).status == Active)
      .expect(worktrees.get(WT0).cursorTree == Tree1)
      .expect(worktrees.get(WT0).revision == 2)
      .expect(worktrees.get(WT1).cursorTree == Tree0)
      .then(taint(WT1))
      .then(mutate(WT1, Tree2))
      .then(recover(WT1))
      .expect(worktrees.get(WT0).cursorTree == Tree1)
      .expect(worktrees.get(WT0).revision == 2)
      .expect(scopes.get(Scope0).status == Active)
      .expect(worktrees.get(WT1).cursorTree == Tree2)
      .expect(scopes.get(Scope3).status == Active)
      .expect(Safety)

  run negativeTestIncorrectActiveScopeEvidenceIsRejected =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(commitAttempt(Attempt0))
      .then(prepare(Attempt1, Start({ scope: Scope1, event: Event1 })))
      .then(commitAttempt(Attempt1))
      .then(mutate(WT0, Tree1))
      .then(prepare(Attempt2, Flush(WT0)))
      .then(commitAttempt(Attempt2))
      .expect(mutationEvents.forall(event =>
        event.activeScopes == Set(Scope0, Scope1) and
        event.attribution == AiContended
      ))
      .expect(Safety)
      .then(all {
        worktrees' = worktrees,
        scopes' = scopes,
        worktreeTrees' = worktreeTrees,
        externalTaint' = externalTaint,
        processedEvents' = processedEvents,
        attempts' = attempts,
        protocolHistory' = protocolHistory,
        taintHistory' = taintHistory,
        evidenceAttempts' = evidenceAttempts,
        mutationEvents' = mutationEvents.map(event =>
          event.with("activeScopes", Set(Scope0)).with("attribution", AiExclusive(Scope0))
        ),
        mbtAction' = MbtStutter,
      })
      .expect(AiExclusiveRequiresExactlyOneActiveScope)
      .expect(NoPositiveAttributionWithUnconfirmedRequiredScope)
      .expect(not(MutationEventsCrossOnlyTrustworthyProtocolStates))
      .expect(not(AttributionMatchesObservedScopes))
      .expect(not(Safety))

  run testMbtDriverTransportsNonDefaultArguments =
    init
      .then(mutate(WT1, Tree3))
      .then(prepare(Attempt5, Flush(WT1)))
      .then(commitAttempt(Attempt5))
      .expect(worktrees.get(WT1).cursorTree == Tree3)
      .expect(worktrees.get(WT1).revision == 1)
      .expect(attempts.get(Attempt5).status == Committed)
      .expect(Safety)

  run testMbtGuardedPrepareInvokesRealPrepare =
    init
      .then(prepare(Attempt0, Start({ scope: Scope0, event: Event0 })))
      .then(prepare(Attempt0, Advance({ scope: Scope0, event: Event1 })))
      .expect(attempts.get(Attempt0).status == Prepared)
      .expect(attempts.get(Attempt0).boundary == Start({ scope: Scope0, event: Event0 }))
      .expect(Safety)

  run testMbtGuardedRecoverInvokesRealRecover =
    init
      .then(recover(WT0))
      .expect(worktrees.get(WT0).cursorTree == Tree0)
      .expect(worktrees.get(WT0).revision == 0)
      .expect(Safety)
}
