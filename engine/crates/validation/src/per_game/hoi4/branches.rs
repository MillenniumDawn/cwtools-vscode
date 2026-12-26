//! HOI4 branches that never run (CW302) and conditions that are never or always true (CW303).

mod logic;
mod swap;

use cwtools_parser::ast::{Child, Leaf, SourceRange, Value};
use cwtools_parser::fix::key_token_range;
use cwtools_rules::rules_types::RuleSet;
use cwtools_string_table::string_table::{StringId, StringTable};
use smallvec::SmallVec;

use crate::ctx::ValidationCtx;
use crate::per_game::common::{Block, as_block, key_len};
use crate::rule_core::alias_overloads;
use crate::{ValidationError, error_codes};
use logic::{Condition, Logic};

pub(crate) struct Keys {
    if_: StringId,
    else_if: StringId,
    else_: StringId,
    limit: StringId,
    or: StringId,
    /// Blocks that don't need all of their conditions.
    counting: [StringId; 2],
    hidden_effect: StringId,
    effect_tooltip: StringId,
    swap_ideas: StringId,
    /// Effects that only show or log something.
    quiet: [StringId; 6],
    /// Triggers whose answer no effect changes.
    fixed: [StringId; 8],
    logic: logic::Keys,
    swap: swap::Keys,
}

impl Keys {
    pub(crate) fn new(table: &StringTable) -> Self {
        let key = |name: &str| table.intern(name).lower;
        Self {
            if_: key("if"),
            else_if: key("else_if"),
            else_: key("else"),
            limit: key("limit"),
            or: key("or"),
            counting: ["not", "count_triggers"].map(key),
            hidden_effect: key("hidden_effect"),
            effect_tooltip: key("effect_tooltip"),
            swap_ideas: key("swap_ideas"),
            quiet: [
                "limit",
                "log",
                "newline",
                "custom_effect_tooltip",
                "effect_tooltip",
                "show_ideas_tooltip",
            ]
            .map(key),
            fixed: [
                "date",
                "tag",
                "original_tag",
                "is_ai",
                "has_dlc",
                "has_start_date",
                "has_game_rule",
                "is_historical_focus_on",
            ]
            .map(key),
            logic: logic::Keys::new(table),
            swap: swap::Keys::new(table),
        }
    }
}

/// What the game has found to be true on its way to a line.
#[derive(Clone, Copy)]
struct Fact<'a> {
    condition: Condition<'a>,
    /// The `limit` that tells it, and the `if` or `else_if` of that `limit`.
    limit: &'a [Child],
    branch: SourceRange,
    /// Whether that is an earlier branch, whose `limit` was not true.
    is_earlier: bool,
    /// Whether an effect ran since, which may have changed it.
    stale: bool,
}

impl Fact<'_> {
    /// What the next branch knows after one with this `limit`.
    fn not_true(self) -> Self {
        Fact {
            condition: self.condition.opposite(),
            is_earlier: true,
            ..self
        }
    }
}

type Facts<'a> = SmallVec<[Fact<'a>; 4]>;

fn make_stale(facts: &mut Facts<'_>) {
    for fact in facts {
        fact.stale = true;
    }
}

/// Where a block stands.
struct Place<'f, 'a> {
    /// Known in front of the block.
    outer: &'f [Fact<'a>],
    /// The `limit` of the block.
    own: Option<Fact<'a>>,
    /// Whether the block is an `if`, `else_if` or `else`.
    is_branch: bool,
}

struct Walk<'a, 'e> {
    logic: Logic<'a>,
    keys: &'a Keys,
    ruleset: &'a RuleSet,
    file_path: &'a crate::FilePath,
    /// The blocks around the current line, each with the position of that line in it.
    path: Vec<(&'a [Child], usize)>,
    errors: &'e mut Vec<ValidationError>,
}

pub(crate) fn check(ctx: &ValidationCtx, errors: &mut Vec<ValidationError>) {
    let keys = Keys::new(ctx.table);
    let mut walk = Walk {
        logic: Logic {
            ast: ctx.ast,
            table: ctx.table,
            index: ctx.type_index,
            keys: &keys.logic,
        },
        keys: &keys,
        ruleset: ctx.ruleset,
        file_path: ctx.file_path,
        path: Vec::new(),
        errors,
    };
    let root = Place {
        outer: &[],
        own: None,
        is_branch: false,
    };
    walk.block(&ctx.ast.root_children, &root);
}

impl<'a> Walk<'a, '_> {
    fn block(&mut self, children: &'a [Child], place: &Place<'_, 'a>) {
        let mut known = place.outer.iter().copied().chain(place.own).collect();
        self.lines(children, place, &mut known);
    }

    fn lines(&mut self, children: &'a [Child], place: &Place<'_, 'a>, known: &mut Facts<'a>) {
        // What the next `else_if` or `else` knows, while there can be one.
        let mut chain: Option<Facts> = None;
        self.path.push((children, 0));
        for (position, child) in children.iter().enumerate() {
            let Some(leaf) = self.leaf(child) else {
                continue;
            };
            if let Some(here) = self.path.last_mut() {
                here.1 = position;
            }
            let key = leaf.key.lower;
            let is_later_branch = key == self.keys.else_if || key == self.keys.else_;
            if !is_later_branch && chain.take().is_some() {
                make_stale(known);
            }
            let is_quiet = self.keys.quiet.contains(&key);
            let Some(block) = as_block(child, self.logic.ast) else {
                if !is_quiet {
                    make_stale(known);
                }
                continue;
            };
            self.contradiction(&block);
            if is_later_branch || key == self.keys.if_ {
                let facts = chain.get_or_insert_with(|| {
                    if is_later_branch {
                        self.inside_its_if(place, &children[..position])
                    } else {
                        known.clone()
                    }
                });
                let is_else = key == self.keys.else_;
                let limit = (!is_else).then(|| self.limit(&block)).flatten();
                let never_runs = self.never_runs(&block, limit.as_ref(), facts);
                let place = Place {
                    outer: if never_runs { &[] } else { facts },
                    own: limit,
                    is_branch: true,
                };
                self.block(block.children, &place);
                facts.extend(limit.map(Fact::not_true));
                continue;
            }
            if key == self.keys.hidden_effect {
                self.lines(block.children, place, known);
                continue;
            }
            // A tooltip may show a swap that is already done.
            if key == self.keys.swap_ideas && !self.is_inside(self.keys.effect_tooltip) {
                self.swap(&block, known, place.own.as_ref());
            }
            let place = Place {
                outer: &[],
                own: self.limit(&block),
                is_branch: false,
            };
            self.block(block.children, &place);
            if !is_quiet {
                make_stale(known);
            }
        }
        if chain.is_some() {
            make_stale(known);
        }
        self.path.pop();
    }

    /// Whether the current line stands in a block with this key, at any depth.
    fn is_inside(&self, key: StringId) -> bool {
        self.path.iter().any(|(children, position)| {
            (self.leaf(&children[*position])).is_some_and(|leaf| leaf.key.lower == key)
        })
    }

    /// What an `else_if` or `else` knows that follows no other branch. Inside of an `if` it
    /// belongs to that `if`.
    fn inside_its_if(&self, place: &Place<'_, 'a>, earlier: &[Child]) -> Facts<'a> {
        let is_if = |child: &Child| {
            self.leaf(child)
                .is_some_and(|leaf| leaf.key.lower == self.keys.if_)
        };
        if !place.is_branch || earlier.iter().any(is_if) {
            return Facts::new();
        }
        let own = place.own.map(Fact::not_true);
        place.outer.iter().copied().chain(own).collect()
    }

    fn leaf(&self, child: &Child) -> Option<&'a Leaf> {
        let Child::Leaf(idx) = child else {
            return None;
        };
        Some(&self.logic.ast.arena.leaves[*idx as usize])
    }

    /// The `limit` of a block. `None` when there are several.
    fn limit(&self, block: &Block<'a>) -> Option<Fact<'a>> {
        let mut limits = block.children.iter().filter_map(|child| {
            as_block(child, self.logic.ast).filter(|inner| inner.key_lower == self.keys.limit)
        });
        let limit = limits.next()?.children;
        limits.next().is_none().then(|| Fact {
            condition: Condition::all_of(limit),
            limit,
            branch: self.key_range(block),
            is_earlier: false,
            stale: false,
        })
    }

    fn key_range(&self, block: &Block<'_>) -> SourceRange {
        let len = key_len(self.logic.table, block.key_lower);
        key_token_range(block.range.start, len)
    }

    /// Reports a branch that can't run after `facts`. In front of an `else_if` or `else`, the
    /// newest of them is about the last branch.
    fn never_runs(
        &mut self,
        block: &Block<'a>,
        limit: Option<&Fact<'a>>,
        facts: &[Fact<'a>],
    ) -> bool {
        let logic = &self.logic;
        let (reason, cause) = if block.key_lower != self.keys.if_
            && let Some((newest, older)) = facts.split_last()
            && self.conflict(newest, older).is_some()
        {
            ("an earlier branch always runs", newest)
        } else if let Some(limit) = limit
            && let Some(fact) = self.conflict(limit, facts)
        {
            let ruled_out = fact.condition.opposite();
            let reason = if !fact.is_earlier {
                "its condition contradicts the one around it"
            } else if logic.implies(limit.condition, ruled_out)
                && logic.implies(ruled_out, limit.condition)
            {
                "an earlier branch has the same condition"
            } else {
                "an earlier branch runs whenever this condition is true"
            };
            (reason, fact)
        } else {
            return false;
        };
        let code = &error_codes::CW302_BRANCH_NEVER_RUNS;
        let related = Some(("this branch", cause.branch));
        self.report(code, reason, self.key_range(block), related);
        true
    }

    /// The fact that can't be true together with `new`, which surely is, and the other facts.
    fn conflict<'f>(&self, new: &Fact<'a>, facts: &'f [Fact<'a>]) -> Option<&'f Fact<'a>> {
        let (fact, part) = facts
            .iter()
            .find_map(|fact| Some((fact, self.ruled_out(fact.condition, fact, new, facts)?)))?;
        (!self.may_change(part, &[fact.limit, new.limit], facts)).then_some(fact)
    }

    /// The part of `condition`, itself a part of `fact`, that `new` and the other facts rule out.
    fn ruled_out(
        &self,
        condition: Condition<'a>,
        fact: &Fact<'a>,
        new: &Fact<'a>,
        others: &[Fact<'a>],
    ) -> Option<Condition<'a>> {
        let logic = &self.logic;
        let rules_out = |other: &Fact<'a>, part: Condition<'a>| {
            (!(fact.stale || other.stale) || self.is_fixed(part))
                && logic.implies(other.condition, part.opposite())
        };
        let is_ruled_out = match condition {
            Condition::All(parts) => {
                return logic
                    .parts(parts)
                    .find_map(|part| self.ruled_out(part, fact, new, others));
            }
            Condition::Any(parts) => {
                logic.parts(parts).any(|part| rules_out(new, part))
                    && logic.parts(parts).all(|part| {
                        rules_out(new, part) || others.iter().any(|other| rules_out(other, part))
                    })
            }
            _ => rules_out(new, condition),
        };
        is_ruled_out.then_some(condition)
    }

    /// Whether no effect can change the answer.
    fn is_fixed(&self, condition: Condition<'a>) -> bool {
        let is_fixed = |trigger| self.keys.fixed.contains(&trigger);
        let with_value = |(trigger, value)| is_fixed(trigger) && !self.logic.is_script_scope(value);
        match condition {
            Condition::All(parts) | Condition::Any(parts) => {
                self.logic.parts(parts).all(|part| self.is_fixed(part))
            }
            Condition::Is { trigger, value, .. } => with_value((trigger, value)),
            Condition::Compares(comparison) => comparison.trigger().is_some_and(with_value),
            Condition::Block { child, .. } => self
                .leaf(child)
                .is_some_and(|leaf| is_fixed(leaf.key.lower)),
        }
    }

    /// Reports two conditions of a block that can't both be true, and an `OR` that always is.
    fn contradiction(&mut self, block: &Block<'a>) {
        if self.keys.counting.contains(&block.key_lower) {
            return;
        }
        let code = &error_codes::CW303_CONTRADICTION;
        let is_or = block.key_lower == self.keys.or;
        if is_or && let Some((trigger, range)) = self.temp_write(block.children) {
            let problem = format!("'{trigger}' counts as true, so this OR always is");
            return self.report(code, &problem, range, None);
        }
        let Some([(first, one), (second, other)]) = self.opposites(block.children, is_or) else {
            return;
        };
        // Such as two modifiers, which are no conditions.
        let are_triggers = self.is_trigger(first) && self.is_trigger(second);
        let may_change = |condition| self.may_change(condition, &[block.children], &[]);
        if !are_triggers || may_change(one) || may_change(other) {
            return;
        }
        let line = first.pos.start.line;
        let when = if is_or { "always" } else { "never" };
        let problem = format!("Together with the condition on line {line}, this is {when} true");
        self.report(
            code,
            &problem,
            second.pos,
            Some(("this condition", first.pos)),
        );
    }

    fn is_trigger(&self, leaf: &Leaf) -> bool {
        let name = self.logic.table.get_string(leaf.key.normal);
        name.is_some_and(|name| {
            !alias_overloads(self.ruleset, self.logic.index, "trigger", &name).is_empty()
        })
    }

    /// The first trigger that writes a temporary variable. It never says no.
    fn temp_write(&self, triggers: &[Child]) -> Option<(String, SourceRange)> {
        let writes = |name: &str| {
            (name.contains("_temp_variable") || name.ends_with("_temp_array"))
                .then(|| name.to_string())
        };
        triggers.iter().find_map(|child| {
            let leaf = self.leaf(child)?;
            let name = self.logic.table.with_string(leaf.key.lower, writes)??;
            Some((name, leaf.pos))
        })
    }

    fn report(
        &mut self,
        code: &error_codes::ErrorCode,
        problem: &str,
        range: SourceRange,
        related: Option<(&'static str, SourceRange)>,
    ) {
        let start = range.start;
        let mut error =
            ValidationError::from_code(code, self.file_path, start.line, start.col, &[problem])
                .with_end(range.end);
        if let Some((note, place)) = related {
            error = error.with_related(note, place);
        }
        self.errors.push(error);
    }

    fn opposites(
        &self,
        children: &'a [Child],
        is_or: bool,
    ) -> Option<[(&'a Leaf, Condition<'a>); 2]> {
        let logic = &self.logic;
        for (i, one) in children.iter().enumerate() {
            if !logic.may_contradict(one) {
                continue;
            }
            let Some(condition) = logic.condition(one) else {
                continue;
            };
            for (j, other) in children.iter().enumerate() {
                // Two that may both contradict something are compared once.
                if i == j || (j < i && logic.may_contradict(other)) {
                    continue;
                }
                let Some(second) = logic.condition(other) else {
                    continue;
                };
                let is_conflict = if is_or {
                    logic.implies(condition.opposite(), second)
                } else {
                    logic.implies(condition, second.opposite())
                };
                if is_conflict {
                    let (one, other) = ((self.leaf(one)?, condition), (self.leaf(other)?, second));
                    return Some(if i < j { [one, other] } else { [other, one] });
                }
            }
        }
        None
    }

    /// Whether `condition` may get another answer the second time: it reads a variable that a
    /// trigger writes in the meantime, or `random`. Scripted triggers may read and write
    /// variables, too, but no script relies on what those of other branches write.
    fn may_change(
        &self,
        condition: Condition<'a>,
        limits: &[&[Child]],
        others: &[Fact<'a>],
    ) -> bool {
        let writes = |name: &str| {
            // Such as `find_highest_in_array` and `get_supply_vehicles_temp`.
            let is_search = name.starts_with("find_") || name.starts_with("get_");
            is_search || name.contains("_temp_") || name.contains("random")
        };
        let reads = self.logic.reads_variable(condition);
        let calls = |limit: &&[Child]| self.mentions(limit, &|name| self.is_script(name));
        if reads && limits.iter().any(calls) {
            return true;
        }
        let others = others.iter().map(|fact| fact.limit);
        let mut limits = limits.iter().copied().chain(others);
        (reads || self.asks_script(condition)) && limits.any(|limit| self.mentions(limit, &writes))
    }

    fn is_script(&self, name: &str) -> bool {
        let index = self.logic.index;
        index.is_some_and(|index| index.contains("scripted_trigger", name))
    }

    /// Whether the answer to `condition` depends on a scripted trigger.
    fn asks_script(&self, condition: Condition<'a>) -> bool {
        let is_script = |name: &str| self.is_script(name);
        match condition {
            Condition::All(parts) | Condition::Any(parts) => {
                self.logic.parts(parts).any(|part| self.asks_script(part))
            }
            Condition::Is { trigger, .. } => {
                self.logic.table.with_string(trigger, is_script) == Some(true)
            }
            Condition::Compares(_) => false,
            Condition::Block { child, .. } => {
                self.mentions(std::slice::from_ref(child), &is_script)
            }
        }
    }

    /// Whether a line in `children` has a key or a value that passes `test`.
    fn mentions(&self, children: &[Child], test: &dyn Fn(&str) -> bool) -> bool {
        let passes = |name: StringId| self.logic.table.with_string(name, test) == Some(true);
        let mut leaves = children.iter().filter_map(|child| self.leaf(child));
        leaves.any(|leaf| {
            passes(leaf.key.lower)
                || match &leaf.value {
                    Value::Clause(children) => self.mentions(children, test),
                    Value::String(value) | Value::QString(value) => passes(value.lower),
                    _ => false,
                }
        })
    }
}
