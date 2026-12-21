//! The explorer (architecture §10.1): the inner loop that chooses among the
//! decisions an execution backend offers, one trial at a time, each from a
//! verified reset.
//!
//! Search is stateless: a trial re-executes the recorded prefix of choices
//! from reset and then extends it, so branches that exist only after a
//! different choice (new operations, spawned actors, tool results) are
//! reached by live execution, never by permuting a saved trace. Every
//! permitted alternative was offered by the adapter in that same trial. No
//! state is fingerprinted, cached or merged.
//!
//! Strategies (`SearchStrategy`):
//! - random: seeded uniform walks; trial `n` is reproducible from the seed.
//! - exhaustive: depth-first over every eligible alternative of every
//!   decision, within the depth bound.
//! - sleep_sets: exhaustive plus sleep sets (Godefroid): an alternative
//!   explored at a decision stays asleep in later siblings until a dependent
//!   alternative runs. Needs only a valid dependence relation.
//! - source_dpor: source-set DPOR with sleep sets (Abdulla et al., POPL
//!   2014, Algorithm 1): each decision starts with one actor and adds a
//!   source-set member for every reversible race found in later executions.
//!   Source-set members are actors: exploring an actor at a decision
//!   explores every alternative it offers there (R7: the outcomes of one
//!   step, such as an injected fault or a recorded value). It relies on
//!   actor labels and `enabled_by`; an offer without them, or an
//!   alternative disabled without running by another actor's step,
//!   degrades the current path and everything after it to full exploration
//!   (sleep sets remain), and the reach report says so.
//!
//! Reductions start only with adapter conformance evidence (`conformance`),
//! and are sound only for trials the depth bound did not cut.
//!
//! R7: faults, timer expiries and data values are alternatives like any
//! other (`choice`). Reach counts them per class (offered at distinct
//! decisions, explored in valid trials), keeps the adapter's exclusions
//! (uncontrolled timers, faults it cannot inject, unrecorded requests) as
//! notes, and says that a recorded set is not an output space.
//!
//! A live adapter that cannot reach quiescence within its bound reports a
//! `stalled` observation ([`STALLED_OP`]): the trial ends as
//! [`End::Stalled`], is never counted as explored and halts the search.

use crate::choice;
use crate::dependence::{Dependence, same_alternative};
use crate::ledger::{Ledger, Nonconformance};
use crate::offer::{self, label};
use crate::rng::SplitMix;
use geo_contracts::session::{Effect, SessionGuard};
use geo_contracts::*;
use std::collections::{BTreeMap, BTreeSet};

/// An execution backend as the explorer sees it: protocol messages in and
/// out. A live adapter frames these over its transport; a finite model
/// answers in-process.
pub trait Adapter {
    /// Reset the world for `trial` and return the fenced context of the
    /// verified reset. Its generation must exceed every earlier one. An
    /// error means the reset could not be verified: the trial is invalid.
    fn begin(&mut self, session: &Id, trial: &Id) -> Result<ExecutionContext, String>;
    /// Deliver the explorer's commands (none: let the adapter start or
    /// report late acknowledgments) and return everything the adapter
    /// emitted until it next waits for the explorer.
    fn exchange(&mut self, inbox: &[Envelope]) -> Vec<Envelope>;
}

#[derive(Debug, Clone)]
pub struct Config {
    pub campaign: Id,
    pub strategy: SearchStrategy,
    pub seed: u64,
    pub budget: SearchBudget,
    pub dependence: Dependence,
}

/// Operation name of the observation a live adapter emits when it could not
/// reach quiescence within its bound (value `reason`, text): an uncontrolled
/// stall, never an explored state.
pub const STALLED_OP: &str = "stalled";

fn stall(o: &Observation) -> Option<String> {
    if o.op.boundary != Boundary::Custom || o.op.name != STALLED_OP {
        return None;
    }
    Some(match o.values.get("reason") {
        Some(Value::Str(s)) => s.clone(),
        _ => "no reason given".into(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// No eligible alternative remained: a terminal state.
    Complete,
    /// Every eligible alternative was asleep: an equivalent execution was
    /// already explored.
    SleepBlocked,
    /// The depth bound (choices per trial, see `drive`) stopped the trial at an open decision.
    DepthCut,
    /// A budget ran out inside the trial; the frontier keeps its position.
    Budget(String),
    /// The adapter's evidence was rejected (nonconformance or unverified
    /// reset). Not counted as explored; the search halts.
    Invalid(Vec<String>),
    /// Re-executing the recorded prefix offered something else; the search halts.
    Divergent(String),
    /// The adapter could not reach quiescence (an uncontrolled stall). Not
    /// counted as explored; the search halts (resume retries the trial).
    Stalled(String),
}

/// One executed trial.
#[derive(Debug, Clone)]
pub struct Trial {
    pub id: Id,
    pub number: u64,
    pub context: Option<ExecutionContext>,
    /// Permitted alternatives, in order.
    pub schedule: Vec<Alternative>,
    /// Offers as received, with the permitted choice filled in.
    pub decisions: Vec<Decision>,
    pub observations: Vec<Observation>,
    pub end: End,
    pub unknown_outcomes: usize,
    /// Settlements that did not report accesses: footprints unverified.
    pub unobserved: usize,
    /// Adapter messages for another context, rejected without effect.
    pub stale_rejected: usize,
}

struct Node {
    at: Digest,
    decision: Decision,
    backtrack: BTreeSet<Id>,
    done: BTreeSet<Id>,
    sleep: Vec<Alternative>,
    chosen: Option<Id>,
    full: bool,
}

impl Node {
    fn chosen_alt(&self) -> &Alternative {
        let c = self.chosen.as_ref().expect("a node on the path has a chosen alternative");
        self.decision.eligible.iter().find(|a| &a.id == c).expect("chosen is eligible")
    }
    fn asleep(&self, a: &Alternative) -> bool {
        self.sleep.iter().any(|s| s.id == a.id)
    }
    fn open(&self) -> impl Iterator<Item = &Alternative> {
        self.decision.eligible.iter().filter(|a| !self.done.contains(&a.id) && !self.asleep(a))
    }
}

struct Visited {
    depth: u32,
    decision: Decision,
    taken: BTreeSet<Id>,
}

pub struct Explorer {
    cfg: Config,
    session: Id,
    generation: u64,
    path: Vec<Node>,
    visited: BTreeMap<Digest, Visited>,
    counts: SearchReach,
    finished: bool,
    exhausted: Option<String>,
    halted: Option<String>,
    degraded: Option<String>,
    /// Notes that are history, not derived from state (budget extensions,
    /// resumes, the adapter's exclusions).
    history: Vec<String>,
    /// Classes of alternatives a random walk took for the first time in the
    /// running trial, counted once the trial is valid.
    taken: Vec<String>,
}

fn reduction(s: SearchStrategy) -> bool {
    matches!(s, SearchStrategy::SleepSets | SearchStrategy::SourceDpor)
}

fn root() -> Digest {
    Digest::of(b"geo-search/prefix")
}

fn extend(at: &Digest, choice: &Id) -> Digest {
    Digest::of(format!("{at}/{choice}").as_bytes())
}

fn generation_of(c: &ExecutionContext) -> Option<u64> {
    match c {
        ExecutionContext::TestTrial { generation, .. } => *generation,
        ExecutionContext::ProductionSession { .. } => None,
    }
}

fn ids(d: &Decision) -> Vec<&str> {
    d.eligible.iter().map(|a| a.id.as_str()).collect()
}

/// The same eligible alternatives with the same content.
fn same_offer(a: &Decision, b: &Decision) -> bool {
    a.eligible.len() == b.eligible.len() && a.eligible.iter().all(|x| b.eligible.iter().any(|y| same_alternative(x, y)))
}

fn empty_reach() -> SearchReach {
    SearchReach {
        trials: 0,
        complete: 0,
        sleep_blocked: 0,
        depth_cut: 0,
        invalid: 0,
        decisions: 0,
        permits: 0,
        unexplored: 0,
        pruned: 0,
        exhausted: None,
        halted: None,
        finished: false,
        notes: vec![],
        choices: None,
    }
}

/// The most steps a trial may take per choice the depth bound allows, however few of them offer a choice.
const MAX_STEPS_PER_CHOICE: usize = 8;

/// The permit budget for `trials` trials at `depth`: one permit per step a trial may take, which is up to
/// [`MAX_STEPS_PER_CHOICE`] per choice the depth bound allows (A18). A budget of `depth + 1` per trial, from before
/// single-way steps stopped counting toward the depth, ended a lookup-heavy agent's search on permits with most of its
/// trials unused.
pub fn permits_for(trials: u64, depth: u32) -> u64 {
    let per_trial = (u64::from(depth.max(1))).saturating_mul(MAX_STEPS_PER_CHOICE as u64);
    trials.saturating_mul(per_trial).max(1)
}

const RESUMED: &str = "resumed";
const EXTENDED: &str = "budget extended";
const EXCLUDED: &str = "excluded by the adapter";

fn bump(r: &mut SearchReach, class: String, offered: u64, explored: u64) {
    let cs = r.choices.get_or_insert_with(Vec::new);
    match cs.iter_mut().find(|c| c.class == class) {
        Some(c) => {
            c.offered += offered;
            c.explored += explored;
        }
        None => {
            cs.push(ChoiceReach { class, offered, explored });
            cs.sort_by(|a, b| a.class.cmp(&b.class));
        }
    }
}

impl Explorer {
    pub fn new(cfg: Config) -> Result<Self, String> {
        if reduction(cfg.strategy) && cfg.dependence.evidence.is_none() {
            return Err(format!(
                "{} trusts declared footprints and causality: it needs adapter conformance evidence; run exhaustive or random until the adapter passes conformance",
                cfg.strategy.as_str()
            ));
        }
        let session = Id::new(format!("{}.search", cfg.campaign)).map_err(|e| e.to_string())?;
        Ok(Explorer {
            cfg,
            session,
            generation: 0,
            path: vec![],
            visited: BTreeMap::new(),
            counts: empty_reach(),
            finished: false,
            exhausted: None,
            halted: None,
            degraded: None,
            history: vec![],
            taken: vec![],
        })
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// Run trials until the frontier is empty, a budget runs out or the
    /// search halts.
    pub fn run<A: Adapter + ?Sized>(&mut self, adapter: &mut A) -> SearchReach {
        while self.next_trial(adapter).is_some() {}
        self.reach()
    }

    /// Execute the next trial, or None when the search has finished, halted
    /// or exhausted a budget (see `reach`).
    pub fn next_trial<A: Adapter + ?Sized>(&mut self, adapter: &mut A) -> Option<Trial> {
        if self.finished || self.halted.is_some() {
            return None;
        }
        if self.counts.trials >= self.cfg.budget.trials {
            self.exhausted = Some("trials".into());
            return None;
        }
        if self.counts.permits >= self.cfg.budget.permits {
            self.exhausted = Some("permits".into());
            return None;
        }
        let number = self.counts.trials;
        self.counts.trials += 1;
        let id = Id::new(format!("t{number}")).expect("valid trial id");
        let mut trial = Trial {
            id: id.clone(),
            number,
            context: None,
            schedule: vec![],
            decisions: vec![],
            observations: vec![],
            end: End::Complete,
            unknown_outcomes: 0,
            unobserved: 0,
            stale_rejected: 0,
        };
        let end = match adapter.begin(&self.session, &id) {
            Err(e) => End::Invalid(vec![format!("reset not verified: {e}")]),
            Ok(ctx) => match generation_of(&ctx) {
                Some(g)
                    if g > self.generation
                        && matches!(&ctx, ExecutionContext::TestTrial { trial, .. } if *trial == id) =>
                {
                    self.generation = g;
                    trial.context = Some(ctx.clone());
                    self.drive(adapter, &ctx, &mut trial)
                }
                _ => End::Invalid(vec![format!(
                    "reset context {} is not a fresh generation of trial {id} (last generation {})",
                    String::from_utf8_lossy(&ctx.encode()),
                    self.generation
                )]),
            },
        };
        match &end {
            End::Complete => self.counts.complete += 1,
            End::SleepBlocked => self.counts.sleep_blocked += 1,
            End::DepthCut => self.counts.depth_cut += 1,
            End::Budget(b) => self.exhausted = Some(b.clone()),
            End::Invalid(why) => {
                self.counts.invalid += 1;
                self.halted = Some(format!("trial {id} invalid: {}", why.join("; ")));
            }
            End::Divergent(why) => {
                self.counts.invalid += 1;
                self.halted = Some(format!("trial {id} diverged: {why}"));
            }
            End::Stalled(why) => {
                self.counts.invalid += 1;
                self.halted = Some(format!("trial {id} stalled (uncontrolled, not explored): {why}"));
            }
        }
        let taken = std::mem::take(&mut self.taken);
        if matches!(end, End::Complete | End::SleepBlocked | End::DepthCut) {
            for c in taken {
                bump(&mut self.counts, c, 0, 1);
            }
            self.after_trial();
        }
        trial.end = end;
        Some(trial)
    }

    fn drive<A: Adapter + ?Sized>(&mut self, adapter: &mut A, ctx: &ExecutionContext, trial: &mut Trial) -> End {
        let mut guard = SessionGuard::with_context(self.session.clone(), ctx.clone());
        let mut ledger = Ledger::new(ctx.clone());
        let mut rng = SplitMix::for_trial(self.cfg.seed, trial.number);
        let mut seq = 0u64;
        let mut at = root();
        let session = self.session.clone();
        let envelope = |seq: u64, body: Command| Envelope {
            protocol: PROTOCOL.into(),
            session: session.clone(),
            context: ctx.clone(),
            seq,
            command: Id::new(format!("x{seq}")).expect("valid command id"),
            body,
        };
        let mut inbox = adapter.exchange(&[]);
        let end = loop {
            self.receive(&mut guard, &mut ledger, inbox, trial);
            if let Some(why) = trial.observations.iter().find_map(stall) {
                break End::Stalled(why);
            }
            self.check_disabled(&mut ledger, trial);
            self.check_enabled(&mut ledger, trial);
            if !ledger.findings().is_empty() {
                break End::Invalid(vec![]);
            }
            let Some(d) = ledger.open().cloned() else {
                if ledger.outstanding() > 0 {
                    // Late acknowledgments get one more exchange; a silent
                    // adapter has dropped them (the ledger reports which).
                    let more = adapter.exchange(&[]);
                    if !more.is_empty() {
                        inbox = more;
                        continue;
                    }
                }
                break End::Complete;
            };
            // The bound is on choices. A step with one way to go (a lookup, a call with nothing to perturb) takes no
            // part of it, or an agent whose tools each make a few lookups would be cut before its third tool's
            // effect and never show a rule that call. A run of single-way steps is still capped.
            let depth = self.cfg.budget.depth as usize;
            let branching = |d: &Decision| d.eligible.len() > 1;
            if (branching(&d) && trial.decisions.iter().filter(|x| branching(x)).count() >= depth)
                || trial.schedule.len() >= depth.saturating_mul(MAX_STEPS_PER_CHOICE)
            {
                break End::DepthCut;
            }
            if self.counts.permits >= self.cfg.budget.permits {
                break End::Budget("permits".into());
            }
            let choice = match self.choose(trial.schedule.len(), &d, &mut rng, &at) {
                Ok(Some(c)) => c,
                Ok(None) => break End::SleepBlocked,
                Err(why) => break End::Divergent(why),
            };
            let env = envelope(seq, Command::Apply { decision: d.id.clone(), choice: choice.clone() });
            seq += 1;
            let alt = match ledger.permit(&d.id, &choice, env.command.clone()) {
                Ok(a) => a,
                Err(e) => break End::Invalid(vec![format!("explorer refused its own permit: {e}")]),
            };
            at = extend(&at, &choice);
            let mut offered = d.clone();
            offered.chosen = Some(choice);
            trial.decisions.push(offered);
            trial.schedule.push(alt);
            self.counts.permits += 1;
            inbox = adapter.exchange(&[env]);
        };
        let reason = match &end {
            End::Complete => "complete".to_string(),
            End::SleepBlocked => "sleep-blocked".into(),
            End::DepthCut => "depth bound".into(),
            End::Budget(b) => format!("{b} budget"),
            End::Invalid(_) => "invalid evidence".into(),
            End::Divergent(_) => "diverged".into(),
            End::Stalled(_) => "stalled".into(),
        };
        let late = adapter.exchange(&[envelope(seq, Command::Stop { reason })]);
        self.receive(&mut guard, &mut ledger, late, trial);
        let excluded: BTreeMap<String, String> = trial.observations.iter().filter_map(choice::exclusion).collect();
        self.note_excluded(&excluded);
        ledger.finish();
        trial.unknown_outcomes = ledger.permits().filter(|p| p.settled == Some(Phase::UnknownOutcome)).count();
        trial.unobserved = ledger.permits().filter(|p| p.settled.is_some() && p.accesses.is_none()).count();
        match end {
            End::Divergent(_) | End::Stalled(_) => end,
            _ if !ledger.findings().is_empty() => {
                End::Invalid(ledger.findings().iter().map(|f| f.to_string()).collect())
            }
            _ => end,
        }
    }

    fn receive(&self, guard: &mut SessionGuard, ledger: &mut Ledger, msgs: Vec<Envelope>, trial: &mut Trial) {
        for env in msgs {
            let r = guard.receive_envelope(env);
            match r.effect {
                Some(Effect::Offer(d)) => ledger.offer(d),
                Some(Effect::Ack { of, status, .. }) => ledger.ack(&of, status),
                Some(Effect::Settle { decision, choice, phase, accesses, .. }) => {
                    ledger.settle(&decision, &choice, phase, accesses)
                }
                Some(Effect::Observe(o)) => trial.observations.push(o),
                Some(Effect::Hello(_)) => {}
                Some(other) => ledger.note(Nonconformance::Unexpected(format!("{other:?}"))),
                None => match r.status {
                    CommandStatus::Duplicate => {}
                    CommandStatus::RejectedStale => trial.stale_rejected += 1,
                    status => ledger.note(Nonconformance::Rejected { status, detail: r.detail }),
                },
            }
        }
    }

    /// An alternative that vanished without running was disabled by what ran
    /// just before; that contradicts declared independence, and source-set
    /// DPOR (which assumes races are reversible unless `enabled_by` says
    /// otherwise) degrades to full exploration. An alternative whose own
    /// actor ran instead (another outcome of the same step: a fault, a
    /// recorded value) is a road not taken, not a disabling: the actor's
    /// alternatives at a decision are explored together.
    fn check_disabled(&mut self, ledger: &mut Ledger, trial: &Trial) {
        for (alt, by) in ledger.take_disabled() {
            let sibling = alt.actor.is_some()
                && by.iter().any(|b| trial.schedule.iter().any(|a| &a.id == b && a.actor == alt.actor));
            if sibling {
                continue;
            }
            for b in &by {
                if let Some(ran) = trial.schedule.iter().find(|a| &a.id == b)
                    && self.cfg.dependence.dependent(&alt, ran).is_none()
                {
                    ledger.note(Nonconformance::DisabledByIndependent { alternative: alt.id.clone(), by: b.clone() });
                }
            }
            if self.cfg.strategy == SearchStrategy::SourceDpor {
                self.degrade(format!("alternative {} was disabled without running", alt.id));
            }
        }
    }

    /// An alternative that newly became eligible right after a step of
    /// another actor was enabled by it. Claiming it was not (a known
    /// `enabled_by` without that step) while declaring the two independent
    /// is a causality lie reductions would trust; unknown causality or
    /// actors are not claims.
    fn check_enabled(&mut self, ledger: &mut Ledger, trial: &Trial) {
        for (alt, by) in ledger.take_appeared() {
            let Some(claimed) = &alt.enabled_by else { continue };
            for b in &by {
                if let Some(ran) = trial.schedule.iter().find(|a| &a.id == b)
                    && alt.actor.is_some()
                    && ran.actor.is_some()
                    && label(ran) != label(&alt)
                    && !claimed.contains(b)
                    && self.cfg.dependence.dependent(&alt, ran).is_none()
                {
                    ledger.note(Nonconformance::EnabledByIndependent { alternative: alt.id.clone(), by: b.clone() });
                }
            }
        }
    }

    /// Account a decision seen for the first time: its non-schedule
    /// alternatives per class and the adapter's exclusions.
    fn first_seen(&mut self, d: &Decision) {
        for c in d.eligible.iter().filter_map(choice::class) {
            bump(&mut self.counts, c, 1, 0);
        }
        self.note_excluded(&d.excluded);
    }

    /// Keep each distinct exclusion reason once, as history (it survives resume).
    fn note_excluded(&mut self, excluded: &BTreeMap<String, String>) {
        for (alt, why) in excluded {
            let note = format!("{EXCLUDED}: {why}");
            if !self.history.iter().any(|h| h.starts_with(&note)) {
                self.history.push(format!("{note} (first: {alt})"));
            }
        }
    }

    fn choose(&mut self, k: usize, d: &Decision, rng: &mut SplitMix, at: &Digest) -> Result<Option<Id>, String> {
        if self.cfg.strategy != SearchStrategy::Random {
            return self.choose_dfs(k, d, at);
        }
        if !self.visited.contains_key(at) {
            self.counts.decisions += 1;
            self.first_seen(d);
            let mut decision = d.clone();
            decision.chosen = None;
            self.visited.insert(at.clone(), Visited { depth: k as u32, decision, taken: BTreeSet::new() });
        }
        let v = self.visited.get_mut(at).expect("inserted");
        if !same_offer(&v.decision, d) {
            return Err(format!("decision {k} offered {:?}, previously {:?}", ids(d), ids(&v.decision)));
        }
        let a = &d.eligible[rng.below(d.eligible.len())];
        if v.taken.insert(a.id.clone())
            && let Some(c) = choice::class(a)
        {
            self.taken.push(c);
        }
        Ok(Some(a.id.clone()))
    }

    fn choose_dfs(&mut self, k: usize, d: &Decision, at: &Digest) -> Result<Option<Id>, String> {
        if let Some(n) = self.path.get(k) {
            if !same_offer(&n.decision, d) {
                return Err(format!("decision {k} offered {:?}, recorded {:?}", ids(d), ids(&n.decision)));
            }
            return Ok(n.chosen.clone());
        }
        let strategy = self.cfg.strategy;
        let mut sleep = vec![];
        if reduction(strategy)
            && let Some(parent) = self.path.last()
        {
            let ran = parent.chosen_alt();
            sleep = parent.sleep.iter().filter(|x| self.cfg.dependence.dependent(x, ran).is_none()).cloned().collect();
            // A sleeping alternative stays asleep only if re-offered unchanged.
            sleep.retain(|x| d.eligible.iter().any(|a| same_alternative(a, x)));
        }
        // An actor offering several alternatives (outcomes of one step: an
        // injected fault, a recorded value) is explored whole: a label in
        // the backtrack set explores every alternative of that actor there.
        if strategy == SearchStrategy::SourceDpor
            && self.degraded.is_none()
            && let Some(why) = offer::causality_gap(d)
        {
            self.degrade(why);
        }
        let full = strategy != SearchStrategy::SourceDpor || self.degraded.is_some();
        let Some(first) = d.eligible.iter().find(|a| !sleep.iter().any(|s| s.id == a.id)).cloned() else {
            // Sleep-blocked: every alternative here continues an execution
            // equivalent to one already explored.
            self.counts.decisions += 1;
            self.first_seen(d);
            self.counts.pruned += d.eligible.len() as u64;
            return Ok(None);
        };
        let backtrack = if full { d.eligible.iter().map(label).collect() } else { BTreeSet::from([label(&first)]) };
        let mut decision = d.clone();
        decision.chosen = None;
        self.path.push(Node {
            at: at.clone(),
            decision,
            backtrack,
            done: BTreeSet::new(),
            sleep,
            chosen: Some(first.id.clone()),
            full,
        });
        self.counts.decisions += 1;
        self.first_seen(d);
        if strategy == SearchStrategy::SourceDpor {
            self.races(k, &first);
        }
        Ok(Some(first.id))
    }

    /// Advance the depth-first frontier after a trial that explored its
    /// deepest choice: mark it done (and asleep, under a reduction), move to
    /// the next alternative a node must still explore, pop finished nodes.
    fn after_trial(&mut self) {
        let strategy = self.cfg.strategy;
        if strategy == SearchStrategy::Random {
            self.finished = self.visited.values().all(|v| v.taken.len() == v.decision.eligible.len());
            return;
        }
        loop {
            let Some(n) = self.path.last_mut() else {
                self.finished = true;
                return;
            };
            if let Some(c) = n.chosen.take() {
                n.done.insert(c.clone());
                // Explored in the valid trial that just ended (or in its
                // subtree): permitted, acknowledged and settled.
                if let Some(class) = n.decision.eligible.iter().find(|a| a.id == c).and_then(choice::class) {
                    bump(&mut self.counts, class, 0, 1);
                }
                if reduction(strategy)
                    && let Some(a) = n.decision.eligible.iter().find(|a| a.id == c).cloned()
                {
                    n.sleep.push(a);
                }
            }
            let next = n.open().find(|a| n.full || n.backtrack.contains(&label(a))).cloned();
            if let Some(a) = next {
                n.chosen = Some(a.id.clone());
                if strategy == SearchStrategy::SourceDpor {
                    let k = self.path.len() - 1;
                    self.races(k, &a);
                }
                return;
            }
            let n = self.path.pop().expect("non-empty");
            self.counts.pruned += n.decision.eligible.iter().filter(|a| !n.done.contains(&a.id)).count() as u64;
        }
    }

    /// Source-set DPOR race analysis for alternative `a` about to run after
    /// the path's first `k` choices: for every reversible race between an
    /// earlier event e and `a` (dependent, different actors, not ordered
    /// through another event, `a` not enabled by e), make sure the decision
    /// before e explores some initial of notdep(e).a.
    fn races(&mut self, k: usize, a: &Alternative) {
        let dep = &self.cfg.dependence;
        let ev: Vec<Alternative> = self.path[..k].iter().map(|n| n.chosen_alt().clone()).collect();
        let mut pred: Vec<BTreeSet<usize>> = Vec::with_capacity(k);
        for j in 0..k {
            let mut p = BTreeSet::new();
            for i in 0..j {
                if dep.dependent(&ev[i], &ev[j]).is_some() {
                    p.insert(i);
                    p.extend(pred[i].iter().copied());
                }
            }
            pred.push(p);
        }
        let mut before_a = BTreeSet::new();
        for (j, e) in ev.iter().enumerate() {
            if dep.dependent(e, a).is_some() {
                before_a.insert(j);
                before_a.extend(pred[j].iter().copied());
            }
        }
        let la = label(a);
        let mut widened = vec![];
        for i in 0..k {
            if label(&ev[i]) == la || dep.dependent(&ev[i], a).is_none() {
                continue;
            }
            if a.enabled_by.as_ref().is_some_and(|e| e.contains(&ev[i].id)) {
                continue;
            }
            if before_a.iter().any(|&j| j > i && pred[j].contains(&i)) {
                continue;
            }
            let v: Vec<&Alternative> =
                (i + 1..k).filter(|&j| !pred[j].contains(&i)).map(|j| &ev[j]).chain(std::iter::once(a)).collect();
            let mut initials: Vec<Id> = vec![];
            for (x, e) in v.iter().enumerate() {
                if !v[..x].iter().any(|y| dep.dependent(y, e).is_some()) {
                    let l = label(e);
                    if !initials.contains(&l) {
                        initials.push(l);
                    }
                }
            }
            let node = &mut self.path[i];
            if node.full || initials.iter().any(|l| node.backtrack.contains(l)) {
                continue;
            }
            let enabled: BTreeSet<Id> = node.decision.eligible.iter().map(label).collect();
            let pick = if initials.contains(&la) && enabled.contains(&la) {
                Some(la.clone())
            } else {
                initials.iter().find(|l| enabled.contains(*l)).cloned()
            };
            match pick {
                Some(l) => {
                    node.backtrack.insert(l);
                }
                None => {
                    node.full = true;
                    node.backtrack = enabled;
                    widened.push(i);
                }
            }
        }
        for i in widened {
            let note = format!("decision at depth {i} explored fully: a race reversal had no eligible initial there");
            if !self.history.contains(&note) {
                self.history.push(note);
            }
        }
    }

    /// Fall back to full exploration (sleep sets remain) on the current path
    /// and every later decision. Finished decisions are unaffected: race
    /// analysis only adds work to decisions on the current path.
    fn degrade(&mut self, why: String) {
        if self.degraded.is_some() {
            return;
        }
        for n in &mut self.path {
            n.full = true;
            n.backtrack = n.decision.eligible.iter().map(label).collect();
        }
        self.degraded = Some(why);
    }

    /// Raise the trial or permit budget. The depth bound is part of the
    /// explored scope and cannot change within one search.
    pub fn extend_budget(&mut self, b: SearchBudget) -> Result<(), String> {
        let old = &self.cfg.budget;
        if b.depth != old.depth {
            return Err("the depth bound is part of the explored scope; start a new search to change it".into());
        }
        if b.trials < old.trials || b.permits < old.permits {
            return Err("a budget can only be extended".into());
        }
        self.history.push(format!(
            "{EXTENDED} from {} trials / {} permits to {} / {}",
            old.trials, old.permits, b.trials, b.permits
        ));
        self.cfg.budget = b;
        self.exhausted = None;
        Ok(())
    }

    /// Bounded reach so far. Never a percentage of possible behaviour.
    pub fn reach(&self) -> SearchReach {
        let mut r = self.counts.clone();
        r.unexplored = if self.cfg.strategy == SearchStrategy::Random {
            self.visited.values().map(|v| (v.decision.eligible.len() - v.taken.len()) as u64).sum()
        } else {
            self.path.iter().map(|n| n.open().count() as u64).sum()
        };
        r.exhausted = self.exhausted.clone();
        r.halted = self.halted.clone();
        r.finished = self.finished;
        let mut notes = self.history.clone();
        let depth = self.cfg.budget.depth;
        if r.depth_cut > 0 {
            notes.push(if reduction(self.cfg.strategy) {
                format!(
                    "reduction not claimed sound: {} trial(s) were cut at depth {depth}; raise the bound or search without reduction",
                    r.depth_cut
                )
            } else {
                format!("{} trial(s) cut at depth {depth}: behaviour beyond the bound is unexplored", r.depth_cut)
            });
        }
        if let Some(why) = &self.degraded {
            notes.push(format!("reduction degraded to full exploration: {why}"));
        }
        if let Some(b) = &r.exhausted {
            notes.push(format!("{b} budget exhausted with {} alternative(s) unexplored in the frontier", r.unexplored));
        }
        if let Some(h) = &r.halted {
            notes.push(format!("halted: {h}"));
        }
        for c in r.choices.iter().flatten() {
            match c.class.as_str() {
                "data:recorded" => notes.push(format!(
                    "{} recorded data alternative(s) offered, {} explored: a recorded set is replayed, not the source's output space",
                    c.offered, c.explored
                )),
                "data:sampled" => notes.push(format!(
                    "{} sampled data alternative(s) offered, {} explored: sampling is not enumeration; finished covers only the samples drawn",
                    c.offered, c.explored
                )),
                _ => {}
            }
        }
        r.notes = notes;
        r
    }

    /// The durable frontier: enough to resume after a restart.
    pub fn frontier(&self) -> Frontier {
        let node = |at: &Digest, depth: u32, d: &Decision| FrontierNode {
            at: at.clone(),
            depth,
            decision: d.clone(),
            backtrack: vec![],
            done: vec![],
            sleep: vec![],
            full: false,
        };
        Frontier {
            campaign: self.cfg.campaign.clone(),
            strategy: self.cfg.strategy,
            seed: self.cfg.seed,
            budget: self.cfg.budget.clone(),
            dependence: self.cfg.dependence.digest(),
            generation: self.generation,
            path: self
                .path
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let mut d = n.decision.clone();
                    d.chosen = n.chosen.clone();
                    FrontierNode {
                        backtrack: n.backtrack.iter().cloned().collect(),
                        done: n.done.iter().cloned().collect(),
                        sleep: n.sleep.clone(),
                        full: n.full,
                        ..node(&n.at, i as u32, &d)
                    }
                })
                .collect(),
            visited: self
                .visited
                .iter()
                .map(|(at, v)| FrontierNode {
                    done: v.taken.iter().cloned().collect(),
                    ..node(at, v.depth, &v.decision)
                })
                .collect(),
            degraded: self.degraded.clone(),
            reach: self.reach(),
        }
    }

    /// An exhaustive depth-first search seeded with a path already executed
    /// through the same adapter (for fix verification: the witness replayed
    /// on a new revision). `path` holds the offers in order with the
    /// permitted choice filled in. The path counts as explored, so the next
    /// trial is its nearest neighbour in depth-first order (the deepest
    /// decision's next alternative) and a bounded trial budget explores
    /// around the witness first. The seed trial itself is not counted as a
    /// trial of this search. Exhaustive only: reductions need conformance
    /// evidence and sleep sets the seed does not carry.
    pub fn seeded(cfg: Config, path: &[Decision]) -> Result<Self, String> {
        if cfg.strategy != SearchStrategy::Exhaustive {
            return Err(format!("a seeded search is exhaustive, not {}", cfg.strategy.as_str()));
        }
        let mut x = Explorer::new(cfg)?;
        let mut at = root();
        for (k, d) in path.iter().enumerate() {
            let chosen = d.chosen.clone().ok_or_else(|| format!("seed decision {k} has no chosen alternative"))?;
            if !d.eligible.iter().any(|a| a.id == chosen) {
                return Err(format!("seed decision {k}: {chosen} was not eligible"));
            }
            let mut decision = d.clone();
            decision.chosen = None;
            x.counts.decisions += 1;
            x.first_seen(&decision);
            x.path.push(Node {
                at: at.clone(),
                backtrack: decision.eligible.iter().map(label).collect(),
                decision,
                done: BTreeSet::new(),
                sleep: vec![],
                chosen: Some(chosen.clone()),
                full: true,
            });
            at = extend(&at, &chosen);
        }
        x.history.push(format!("seeded with a {}-decision path executed before this search", path.len()));
        x.after_trial();
        Ok(x)
    }

    /// Resume from a durable frontier under the same dependence policy and
    /// budget. Consumption carries over; a halted search retries the trial
    /// that halted it.
    pub fn resume(f: Frontier, dependence: Dependence) -> Result<Self, String> {
        if f.dependence != dependence.digest() {
            return Err("the frontier was computed under a different dependence policy (monitors or evidence)".into());
        }
        let cfg = Config { campaign: f.campaign, strategy: f.strategy, seed: f.seed, budget: f.budget, dependence };
        let mut x = Explorer::new(cfg)?;
        x.generation = f.generation;
        for (i, n) in f.path.into_iter().enumerate() {
            let mut decision = n.decision;
            let chosen = decision.chosen.take();
            if chosen.is_none() || n.depth as usize != i {
                return Err(format!("frontier path node {i} is not a chosen prefix"));
            }
            x.path.push(Node {
                at: n.at,
                decision,
                backtrack: n.backtrack.into_iter().collect(),
                done: n.done.into_iter().collect(),
                sleep: n.sleep,
                chosen,
                full: n.full,
            });
        }
        for n in f.visited {
            x.visited
                .insert(n.at, Visited { depth: n.depth, decision: n.decision, taken: n.done.into_iter().collect() });
        }
        x.degraded = f.degraded;
        x.finished = f.reach.finished;
        x.history = f
            .reach
            .notes
            .iter()
            .filter(|n| [EXTENDED, RESUMED, EXCLUDED].iter().any(|p| n.starts_with(p)))
            .cloned()
            .collect();
        if let Some(h) = &f.reach.halted {
            x.history.push(format!("{RESUMED} after halt ({h})"));
        }
        x.counts = SearchReach { exhausted: None, halted: None, notes: vec![], ..f.reach };
        Ok(x)
    }
}
