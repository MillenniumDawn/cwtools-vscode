use cwtools_game::constants::Game;
use cwtools_game::scope_engine::{ScopeContext, ScopeId};
use cwtools_localization::LocIndex;
use cwtools_parser::ast::{Leaf, ParsedFile, SourcePos};
use cwtools_rules::rules_types::{
    NewRule, RULE_BODY_INDEX_MIN_RULES, RuleBodyCandidateIndex, RuleSet,
};
use cwtools_string_table::string_table::StringTable;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::Arc;

const ALIAS_BRANCH_BUDGET: usize = 65_536;
const INLINE_SCRIPT_EXPANSION_BUDGET: usize = 4_096;

const ALIAS_MEMO_ARM_AFTER: usize = ALIAS_BRANCH_BUDGET / 2;

const ALIAS_MEMO_ENTRIES: usize = 4_096;

const ALIAS_MEMO_ENTRY_ERRORS: usize = 128;

#[derive(Clone, Copy)]
pub(crate) struct AliasBranchBudgetExhaustion {
    pub(crate) pos: SourcePos,
    pub(crate) end: Option<SourcePos>,
}

pub(crate) struct AliasBranchBudget {
    remaining: usize,
    exhaustion: Option<AliasBranchBudgetExhaustion>,
    inline_script_source: Option<InlineScriptAliasBranchSource>,
}

#[derive(Clone)]
pub(crate) struct InlineScriptAliasBranchSource {
    pub(crate) logical_path: String,
    pub(crate) line: u32,
}

impl Default for AliasBranchBudget {
    fn default() -> Self {
        Self {
            remaining: ALIAS_BRANCH_BUDGET,
            exhaustion: None,
            inline_script_source: None,
        }
    }
}

impl AliasBranchBudget {
    fn reserve(&mut self, branches: usize, pos: SourcePos, end: Option<SourcePos>) -> bool {
        if branches <= self.remaining {
            self.remaining -= branches;
            true
        } else {
            self.exhaustion
                .get_or_insert(AliasBranchBudgetExhaustion { pos, end });
            false
        }
    }

    fn spent(&self) -> usize {
        ALIAS_BRANCH_BUDGET - self.remaining
    }
}

#[derive(Clone, Copy)]
pub(crate) struct InlineScriptExpansionBudgetExhaustion {
    pub(crate) pos: SourcePos,
    pub(crate) end: Option<SourcePos>,
}

pub(crate) struct InlineScriptExpansionBudget {
    remaining: usize,
    exhaustion: Option<InlineScriptExpansionBudgetExhaustion>,
    origin: Option<(SourcePos, Option<SourcePos>)>,
}

impl Default for InlineScriptExpansionBudget {
    fn default() -> Self {
        Self {
            remaining: INLINE_SCRIPT_EXPANSION_BUDGET,
            exhaustion: None,
            origin: None,
        }
    }
}

impl InlineScriptExpansionBudget {
    fn reserve(&mut self, pos: SourcePos, end: Option<SourcePos>, nested: bool) -> bool {
        if !nested {
            self.origin = Some((pos, end));
        }
        if self.remaining > 0 {
            self.remaining -= 1;
            true
        } else {
            let (pos, end) = if nested {
                self.origin.unwrap_or((pos, end))
            } else {
                (pos, end)
            };
            self.exhaustion
                .get_or_insert(InlineScriptExpansionBudgetExhaustion { pos, end });
            false
        }
    }
}

#[derive(PartialEq, Eq, Hash)]
struct ScopeKey {
    root: ScopeId,
    scopes: SmallVec<[ScopeId; 8]>,
    from: SmallVec<[ScopeId; 4]>,
}

impl ScopeKey {
    fn of(sc: &ScopeContext) -> Self {
        Self {
            root: sc.root,
            scopes: sc.scopes.iter().copied().collect(),
            from: sc.from.iter().copied().collect(),
        }
    }
}

#[derive(PartialEq, Eq, Hash)]
pub(crate) struct AliasMemoKey {
    category: Box<str>,
    key: Box<str>,
    span: (u32, u16, u32, u16),
    scope: Option<ScopeKey>,
    loop_vars: Box<[Box<str>]>,
}

struct AliasMemoEntry {
    errors: Vec<crate::common::ValidationError>,
}

#[derive(Default)]
pub(crate) struct AliasMemo {
    entries: FxHashMap<AliasMemoKey, AliasMemoEntry>,
}

#[derive(PartialEq, Eq, Hash)]
pub(crate) struct SubtypeMergeMemoKey {
    pub(crate) type_identity: usize,
    // Points into the borrowed RuleSet for this validation run.
    pub(crate) inner_rules_identity: (usize, usize),
    pub(crate) matched_subtype_indices: SmallVec<[usize; 4]>,
    pub(crate) union_all_subtypes: bool,
}

#[derive(Default)]
pub(crate) struct SubtypeMergeMemo {
    pub(crate) entries: FxHashMap<SubtypeMergeMemoKey, Arc<[NewRule]>>,
    /// Candidate indexes for the wide merged bodies in `entries`, keyed by the
    /// merged body's identity. `entries` keeps each body alive, so the
    /// identity cannot be reused while the memo lives (#1669).
    pub(crate) indexes: FxHashMap<(usize, usize), Arc<RuleBodyCandidateIndex>>,
}

pub(crate) struct ValidationCtx<'a> {
    pub(crate) ast: &'a ParsedFile,
    pub(crate) ruleset: &'a RuleSet,
    pub(crate) table: &'a StringTable,
    /// What diagnostics and the type index call the file. Match path rules on `logical_path`.
    pub(crate) file_path: &'a crate::common::FilePath,
    pub(crate) logical_path: &'a str,
    pub(crate) game: Option<Game>,
    pub(crate) type_index: Option<&'a cwtools_index::TypeIndex>,
    pub(crate) modifier_keys: Option<&'a HashSet<String>>,
    pub(crate) loc_index: Option<&'a LocIndex>,
    pub(crate) extra_loc_keys: Option<&'a HashSet<String>>,
    pub(crate) inline_scripts: Option<&'a crate::inline_script::InlineScripts>,
    pub(crate) scope_checks: bool,
    pub(crate) var_checks: bool,
    pub(crate) loop_vars: RefCell<Vec<String>>,
    /// Inside a block with [`meta_text`](cwtools_rules::rules_types::Options::meta_text).
    pub(crate) in_meta_text: Cell<bool>,
    pub(crate) alias_branch_budget: &'a RefCell<AliasBranchBudget>,
    pub(crate) inline_script_expansion_budget: &'a RefCell<InlineScriptExpansionBudget>,
    pub(crate) inline_stack: &'a RefCell<Vec<String>>,
    pub(crate) alias_memo: RefCell<AliasMemo>,
    pub(crate) subtype_merge_memo: RefCell<SubtypeMergeMemo>,
    pub(crate) type_uses: Option<&'a RefCell<crate::references::UsedInstances>>,
    pub(crate) cancel: Option<&'a crate::CancelFlag>,
}

impl<'a> ValidationCtx<'a> {
    /// The memoized candidate index for `rules` when it is a wide merged
    /// subtype body from this run's memo.
    pub(crate) fn merged_body_index(
        &self,
        rules: &[NewRule],
    ) -> Option<Arc<RuleBodyCandidateIndex>> {
        if rules.len() <= RULE_BODY_INDEX_MIN_RULES {
            return None;
        }
        self.subtype_merge_memo
            .borrow()
            .indexes
            .get(&(rules.as_ptr() as usize, rules.len()))
            .cloned()
    }

    pub(crate) fn for_inline_body<'b>(&'b self, ast: &'b ParsedFile) -> ValidationCtx<'b>
    where
        'a: 'b,
    {
        ValidationCtx {
            ast,
            ruleset: self.ruleset,
            table: self.table,
            file_path: self.file_path,
            logical_path: self.logical_path,
            game: self.game,
            type_index: self.type_index,
            modifier_keys: self.modifier_keys,
            loc_index: self.loc_index,
            extra_loc_keys: self.extra_loc_keys,
            inline_scripts: self.inline_scripts,
            scope_checks: self.scope_checks,
            var_checks: self.var_checks,
            loop_vars: RefCell::new(self.loop_vars.borrow().clone()),
            in_meta_text: self.in_meta_text.clone(),
            alias_branch_budget: self.alias_branch_budget,
            inline_script_expansion_budget: self.inline_script_expansion_budget,
            inline_stack: self.inline_stack,
            alias_memo: RefCell::new(AliasMemo::default()),
            subtype_merge_memo: RefCell::new(SubtypeMergeMemo::default()),
            type_uses: self.type_uses,
            cancel: self.cancel,
        }
    }

    pub(crate) fn tracks_type_uses(&self, type_name: &str) -> bool {
        self.type_uses.is_some()
            && crate::references::is_tracked(self.ruleset, self.game, type_name)
    }

    pub(crate) fn mark_type_use(&self, type_name: &str, instance: &str) {
        if let Some(sink) = self.type_uses {
            sink.borrow_mut().mark(type_name, instance);
        }
    }

    pub(crate) fn reserve_alias_branches(
        &self,
        branches: usize,
        pos: SourcePos,
        end: Option<SourcePos>,
    ) -> bool {
        let mut budget = self.alias_branch_budget.borrow_mut();
        let was_exhausted = budget.exhaustion.is_some();
        let accepted = budget.reserve(branches, pos, end);
        let newly_exhausted = !accepted && !was_exhausted;
        drop(budget);
        if newly_exhausted {
            let logical_path = {
                let stack = self.inline_stack.borrow();
                stack.last().and_then(|name| {
                    self.inline_scripts
                        .and_then(|scripts| scripts.logical_path(name))
                        .map(str::to_owned)
                })
            };
            if let (Some(logical_path), Some((origin, end))) = (
                logical_path,
                self.inline_script_expansion_budget.borrow().origin,
            ) {
                let mut budget = self.alias_branch_budget.borrow_mut();
                if let Some(exhaustion) = &mut budget.exhaustion {
                    exhaustion.pos = origin;
                    exhaustion.end = end;
                }
                budget.inline_script_source = Some(InlineScriptAliasBranchSource {
                    logical_path,
                    line: pos.line,
                });
            }
            self.mark_all_tracked_type_uses();
        }
        accepted
    }

    fn mark_all_tracked_type_uses(&self) {
        let (Some(type_index), Some(sink)) = (self.type_index, self.type_uses) else {
            return;
        };
        let mut uses = sink.borrow_mut();
        for type_def in &self.ruleset.types {
            if !crate::references::is_tracked(self.ruleset, self.game, &type_def.name) {
                continue;
            }
            for (_, instance) in type_index.instances(&type_def.name) {
                uses.mark(&type_def.name, &instance.name);
            }
        }
    }

    pub(crate) fn alias_branches_evaluated(&self) -> usize {
        self.alias_branch_budget.borrow().spent()
    }

    pub(crate) fn alias_memo_key(
        &self,
        category: &str,
        key: &str,
        leaf: Option<&Leaf>,
        clause_children: Option<&[cwtools_parser::ast::Child]>,
        scope_context: &Option<ScopeContext>,
    ) -> Option<AliasMemoKey> {
        if self.alias_branch_budget.borrow().spent() < ALIAS_MEMO_ARM_AFTER {
            return None;
        }
        let leaf = leaf.filter(|_| clause_children.is_none())?;
        Some(AliasMemoKey {
            category: category.into(),
            key: key.into(),
            span: (
                leaf.pos.start.line,
                leaf.pos.start.col,
                leaf.pos.end.line,
                leaf.pos.end.col,
            ),
            scope: scope_context.as_ref().map(ScopeKey::of),
            loop_vars: self
                .loop_vars
                .borrow()
                .iter()
                .map(|v| v.as_str().into())
                .collect(),
        })
    }

    pub(crate) fn alias_memo_replay(
        &self,
        key: &AliasMemoKey,
        errors: &mut Vec<crate::common::ValidationError>,
    ) -> bool {
        let memo = self.alias_memo.borrow();
        let Some(entry) = memo.entries.get(key) else {
            return false;
        };
        errors.extend(entry.errors.iter().cloned());
        true
    }

    pub(crate) fn alias_memo_store(
        &self,
        key: AliasMemoKey,
        errors: &[crate::common::ValidationError],
    ) {
        let mut memo = self.alias_memo.borrow_mut();
        if memo.entries.len() >= ALIAS_MEMO_ENTRIES || errors.len() > ALIAS_MEMO_ENTRY_ERRORS {
            return;
        }
        memo.entries.insert(
            key,
            AliasMemoEntry {
                errors: errors.to_vec(),
            },
        );
    }

    pub(crate) fn reserve_inline_script_expansion(
        &self,
        pos: SourcePos,
        end: Option<SourcePos>,
    ) -> bool {
        let nested = !self.inline_stack.borrow().is_empty();
        self.inline_script_expansion_budget
            .borrow_mut()
            .reserve(pos, end, nested)
    }

    pub(crate) fn inline_script_expansion_budget_exhaustion(
        &self,
    ) -> Option<InlineScriptExpansionBudgetExhaustion> {
        self.inline_script_expansion_budget.borrow().exhaustion
    }

    pub(crate) fn inline_script_expansion_budget_exhausted(&self) -> bool {
        self.inline_script_expansion_budget_exhaustion().is_some()
    }

    pub(crate) fn alias_branch_budget_exhaustion(&self) -> Option<AliasBranchBudgetExhaustion> {
        self.alias_branch_budget.borrow().exhaustion
    }

    pub(crate) fn alias_branch_budget_exhausted(&self) -> bool {
        self.alias_branch_budget_exhaustion().is_some()
    }

    /// The caller's cancellation signal, if this run has one (#1196).
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.is_some_and(|flag| flag.is_cancelled())
    }

    /// True when the traversal must stop: budget exhausted or cancelled (#1196).
    pub(crate) fn stop_traversal(&self) -> bool {
        self.alias_branch_budget_exhausted() || self.cancelled()
    }

    pub(crate) fn alias_branch_budget_inline_script_source(
        &self,
    ) -> Option<InlineScriptAliasBranchSource> {
        self.alias_branch_budget
            .borrow()
            .inline_script_source
            .clone()
    }

    pub(crate) fn is_loop_var(&self, name: &str) -> bool {
        thread_local! {
            static NORM_BUF: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
        }
        NORM_BUF.with(|buf| {
            let mut buf = buf.borrow_mut();
            cwtools_index::VarIndex::normalize_into(name, &mut buf);
            self.loop_vars.borrow().iter().any(|v| v == buf.as_str())
        })
    }
}
