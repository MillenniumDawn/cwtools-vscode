//! HOI4 `swap_ideas` that does nothing, or that removes another idea than its condition asks for
//! (CW304).

use cwtools_parser::ast::{Child, SourceRange, Value};
use cwtools_string_table::string_table::{StringId, StringTable, StringTokens};

use super::logic::{Condition, Operand};
use super::{Fact, Walk};
use crate::error_codes;
use crate::per_game::common::Block;

pub(super) struct Keys {
    has_idea: StringId,
    remove_idea: StringId,
    add_idea: StringId,
    /// With these, `swap_ideas` can also renew an idea.
    days: [StringId; 2],
    /// Lines around the swap that may tell which ideas the country has.
    tells: [StringId; 10],
}

impl Keys {
    pub(super) fn new(table: &StringTable) -> Self {
        let key = |name: &str| table.intern(name).lower;
        Self {
            has_idea: key("has_idea"),
            remove_idea: key("remove_idea"),
            add_idea: key("add_idea"),
            days: ["days", "add_days"].map(key),
            tells: [
                "limit",
                "trigger",
                "available",
                "visible",
                "allowed",
                "activation",
                "add_ideas",
                "add_timed_idea",
                "swap_ideas",
                "hidden_effect",
            ]
            .map(key),
        }
    }
}

impl<'a> Walk<'a, '_> {
    /// `known` is what is known in front of `swap_ideas`, and `limit` belongs to the block
    /// around it.
    pub(super) fn swap(&mut self, block: &Block<'a>, known: &[Fact<'a>], limit: Option<&Fact<'a>>) {
        let (mut removed, mut added, mut has_days) = (None, None, false);
        for leaf in block.children.iter().filter_map(|child| self.leaf(child)) {
            let key = leaf.key.lower;
            has_days |= self.keys.swap.days.contains(&key);
            let Value::String(idea) = leaf.value else {
                continue;
            };
            if key == self.keys.swap.remove_idea {
                removed = Some((idea, leaf.pos));
            } else if key == self.keys.swap.add_idea {
                added = Some(idea.lower);
            }
        }
        let (Some((idea, range)), Some(added)) = (removed, added) else {
            return;
        };
        let Some(name) = self.logic.table.get_string(idea.normal) else {
            return;
        };
        let id = idea.lower;
        let lacks_it = Condition::Is {
            trigger: self.keys.swap.has_idea,
            value: Operand::Text(id),
            negated: true,
        };
        let says_so = |fact: &&Fact<'a>| {
            // An `else` often swaps the idea of the first branch, too, to add the new one.
            !fact.is_earlier && !fact.stale && self.logic.implies(fact.condition, lacks_it)
        };
        let (problem, branch) = if added == id {
            if has_days {
                return;
            }
            (format!("'{name}' is swapped for itself"), None)
        } else if let Some(fact) = known.iter().find(says_so) {
            let problem =
                format!("This removes '{name}', but the condition says that the country lacks it");
            (problem, Some(fact.branch))
        } else if let Some((asked, branch)) = limit.and_then(|limit| self.other_idea(limit, id)) {
            let problem = format!("This removes '{name}', but the condition asks for '{asked}'");
            (problem, Some(branch))
        } else {
            return;
        };
        let related = branch.map(|branch| ("the condition of this branch", branch));
        self.report(
            &error_codes::CW304_WRONG_IDEA_SWAP,
            &problem,
            range,
            related,
        );
    }

    /// The idea that `limit` asks for, when it asks for nothing but ideas and nothing else tells
    /// that the country has the idea that the swap removes.
    fn other_idea(&self, limit: &Fact<'a>, removed: StringId) -> Option<(String, SourceRange)> {
        let mut asked = Vec::new();
        if !self.is_idea(removed)
            || !self.asked_ideas(limit.condition, &mut asked)
            || asked.contains(&removed)
        {
            return None;
        }
        let mut in_branch = true;
        for (depth, (children, position)) in self.path.iter().rev().enumerate() {
            // `hidden_effect` is a part of the branch around it.
            in_branch &= depth == 0
                || (self.leaf(&children[*position]))
                    .is_some_and(|leaf| leaf.key.lower == self.keys.hidden_effect);
            for (i, child) in children.iter().enumerate() {
                let Some(leaf) = self.leaf(child).filter(|_| i != *position) else {
                    continue;
                };
                let key = leaf.key.lower;
                let tells = self.keys.swap.tells.contains(&key);
                // The rest of the branch may be what the condition is for.
                let is_rest = in_branch && key != self.keys.limit;
                if (is_rest && self.names_one_of(child, &asked).is_some())
                    || ((is_rest || tells) && self.names_one_of(child, &[removed]).is_some())
                {
                    return None;
                }
            }
        }
        let first = asked.first().copied()?;
        let name = limit
            .limit
            .iter()
            .find_map(|child| self.names_one_of(child, &[first]))?;
        Some((self.logic.table.get_string(name.normal)?, limit.branch))
    }

    fn is_idea(&self, name: StringId) -> bool {
        let index = self.logic.index;
        let is_known = |name: &str| index.is_some_and(|index| index.contains("idea", name));
        self.logic.table.with_string(name, is_known) == Some(true)
    }

    /// The first value inside of `child` that is one of `names`.
    fn names_one_of(&self, child: &Child, names: &[StringId]) -> Option<StringTokens> {
        let arena = &self.logic.ast.arena;
        let value = match child {
            Child::Leaf(idx) => &arena.leaves[*idx as usize].value,
            Child::LeafValue(idx) => &arena.leaf_values[*idx as usize].value,
            Child::Comment(_) | Child::ConditionalParam(_) => return None,
        };
        match value {
            Value::Clause(children) => children
                .iter()
                .find_map(|child| self.names_one_of(child, names)),
            Value::String(name) | Value::QString(name) => {
                names.contains(&name.lower).then_some(*name)
            }
            _ => None,
        }
    }

    /// Collects the ideas a condition asks for. `false` when it asks for anything else, too.
    fn asked_ideas(&self, condition: Condition<'a>, asked: &mut Vec<StringId>) -> bool {
        match condition {
            Condition::All(parts) | Condition::Any(parts) => self
                .logic
                .parts(parts)
                .all(|part| self.asked_ideas(part, asked)),
            Condition::Is {
                trigger,
                value: Operand::Text(idea),
                negated,
            } if trigger == self.keys.swap.has_idea && self.is_idea(idea) => {
                if !negated {
                    asked.push(idea);
                }
                true
            }
            _ => false,
        }
    }
}
