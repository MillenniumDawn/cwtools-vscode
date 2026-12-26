//! What a HOI4 condition says about another one, judged by their text alone.

use std::cell::Cell;
use std::cmp::Ordering;

use cwtools_index::TypeIndex;
use cwtools_parser::ast::{Child, Operator, ParsedFile, Value};
use cwtools_string_table::string_table::{StringId, StringTable};

/// How many conditions [`Logic::implies`] compares at most. Each level of nested blocks can double
/// the work, so a few lines could keep it busy for hours.
const MAX_STEPS: u32 = 100_000;

pub(super) struct Keys {
    and: StringId,
    or: StringId,
    not: StringId,
    /// `AND` with a tooltip of its own.
    with_tooltip: [StringId; 3],
    /// The fields of such a block that are no conditions.
    tooltips: [StringId; 2],
    check_variable: StringId,
    var: StringId,
    value: StringId,
    compare: StringId,
    /// Triggers that take a country tag and hold for one country at most.
    one_country: [StringId; 4],
    has_government: StringId,
}

impl Keys {
    pub(super) fn new(table: &StringTable) -> Self {
        let key = |name: &str| table.intern(name).lower;
        Self {
            and: key("and"),
            or: key("or"),
            not: key("not"),
            with_tooltip: [
                key("hidden_trigger"),
                key("custom_trigger_tooltip"),
                key("custom_override_tooltip"),
            ],
            tooltips: [key("tooltip"), key("not_tooltip")],
            check_variable: key("check_variable"),
            var: key("var"),
            value: key("value"),
            compare: key("compare"),
            one_country: [
                key("tag"),
                key("original_tag"),
                key("is_owned_by"),
                key("is_controlled_by"),
            ],
            has_government: key("has_government"),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Relation {
    Less,
    LessOrEqual,
    Equal,
    NotEqual,
    GreaterOrEqual,
    Greater,
}

impl Relation {
    fn opposite(self) -> Self {
        match self {
            Relation::Less => Relation::GreaterOrEqual,
            Relation::LessOrEqual => Relation::Greater,
            Relation::Equal => Relation::NotEqual,
            Relation::NotEqual => Relation::Equal,
            Relation::GreaterOrEqual => Relation::Less,
            Relation::Greater => Relation::LessOrEqual,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Operand {
    Bool(bool),
    Number(f64),
    /// Year, month, day and hour.
    Date([u32; 4]),
    Text(StringId),
}

impl Operand {
    /// `None` when the text does not tell, as for two variables.
    fn compare(self, other: Self) -> Option<Ordering> {
        match (self, other) {
            (Operand::Number(a), Operand::Number(b)) => a.partial_cmp(&b),
            (Operand::Date(a), Operand::Date(b)) => Some(a.cmp(&b)),
            _ => (self == other).then_some(Ordering::Equal),
        }
    }
}

/// `date > 2009.1.1` or `check_variable = { x > 5 }`.
#[derive(Clone, Copy)]
pub(super) struct Comparison {
    /// The variable, or else the trigger.
    subject: StringId,
    is_variable: bool,
    relation: Relation,
    value: Operand,
}

impl Comparison {
    /// The trigger and what it compares with, when it is not `check_variable`.
    pub(super) fn trigger(self) -> Option<(StringId, Operand)> {
        (!self.is_variable).then_some((self.subject, self.value))
    }

    fn implies(self, goal: Self) -> bool {
        use Relation::{Equal, Greater, GreaterOrEqual, Less, LessOrEqual, NotEqual};
        if (self.subject, self.is_variable) != (goal.subject, goal.is_variable) {
            return false;
        }
        let Some(order) = self.value.compare(goal.value) else {
            return false;
        };
        match (self.relation, goal.relation) {
            (Equal, Equal) | (NotEqual, NotEqual) => order.is_eq(),
            (Equal, NotEqual) => order.is_ne(),
            (Greater, Greater | GreaterOrEqual | NotEqual)
            | (GreaterOrEqual | Equal, GreaterOrEqual) => order.is_ge(),
            (GreaterOrEqual | Equal, Greater) | (GreaterOrEqual, NotEqual) => order.is_gt(),
            (Less, Less | LessOrEqual | NotEqual) | (LessOrEqual | Equal, LessOrEqual) => {
                order.is_le()
            }
            (LessOrEqual | Equal, Less) | (LessOrEqual, NotEqual) => order.is_lt(),
            _ => false,
        }
    }
}

/// The conditions of a block, or the opposite of each.
#[derive(Clone, Copy)]
pub(super) struct Parts<'a> {
    children: &'a [Child],
    negated: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Condition<'a> {
    All(Parts<'a>),
    Any(Parts<'a>),
    /// `has_idea = my_idea`
    Is {
        trigger: StringId,
        value: Operand,
        negated: bool,
    },
    Compares(Comparison),
    /// Any other block. All that is known is whether another one has the same text.
    Block {
        child: &'a Child,
        negated: bool,
    },
}

impl<'a> Condition<'a> {
    /// All conditions of a `limit` or another block with triggers.
    pub(super) fn all_of(children: &'a [Child]) -> Self {
        Condition::All(Parts {
            children,
            negated: false,
        })
    }

    pub(super) fn opposite(self) -> Self {
        let flip = |parts: Parts<'a>| Parts {
            negated: !parts.negated,
            ..parts
        };
        match self {
            Condition::All(parts) => Condition::Any(flip(parts)),
            Condition::Any(parts) => Condition::All(flip(parts)),
            Condition::Is {
                trigger,
                value,
                negated,
            } => Condition::Is {
                trigger,
                value,
                negated: !negated,
            },
            Condition::Compares(comparison) => Condition::Compares(Comparison {
                relation: comparison.relation.opposite(),
                ..comparison
            }),
            Condition::Block { child, negated } => Condition::Block {
                child,
                negated: !negated,
            },
        }
    }
}

pub(super) struct Logic<'a> {
    pub(super) ast: &'a ParsedFile,
    pub(super) table: &'a StringTable,
    pub(super) index: Option<&'a TypeIndex>,
    pub(super) keys: &'a Keys,
}

impl<'a> Logic<'a> {
    /// `None` for what is no condition: a comment, a tooltip, or a write to a temporary variable.
    pub(super) fn condition(&self, child: &'a Child) -> Option<Condition<'a>> {
        self.read(child, false)
    }

    /// Whether a block such as `set_temp_variable = { ... }` writes a temporary variable. The game
    /// leaves it out: it makes no `OR` true, and it is not false inside of a `NOT`.
    fn is_temp_write(&self, key: StringId) -> bool {
        let writes = |name: &str| name.contains("_temp_variable") || name.ends_with("_temp_array");
        self.table.with_string(key, writes) == Some(true)
    }

    fn read(&self, child: &'a Child, negated: bool) -> Option<Condition<'a>> {
        let unknown = Condition::Block { child, negated };
        let leaf = match child {
            Child::Comment(_) => return None,
            Child::Leaf(idx) => &self.ast.arena.leaves[*idx as usize],
            Child::LeafValue(_) | Child::ConditionalParam(_) => return Some(unknown),
        };
        let keys = &self.keys;
        let key = leaf.key.lower;
        if keys.tooltips.contains(&key) {
            return None;
        }
        let Value::Clause(children) = &leaf.value else {
            let read = if leaf.op == Operator::Equals {
                self.operand(&leaf.value, false).map(|value| Condition::Is {
                    trigger: key,
                    value,
                    negated,
                })
            } else {
                relation(leaf.op)
                    .and_then(|relation| self.compares(key, false, relation, &leaf.value, negated))
            };
            return Some(read.unwrap_or(unknown));
        };
        if key == keys.check_variable {
            return Some(self.variable(children, negated).unwrap_or(unknown));
        }
        let is_not = key == keys.not;
        let is_all = is_not || key == keys.and || keys.with_tooltip.contains(&key);
        if !is_all && key != keys.or {
            return (!self.is_temp_write(key)).then_some(unknown);
        }
        let parts = Parts {
            children,
            negated: negated != is_not,
        };
        let count = self.parts(parts).take(2).count();
        // What `NOT` with several conditions means has its own warning.
        Some(if count == 0 || (is_not && count > 1) {
            unknown
        } else if is_all != negated {
            Condition::All(parts)
        } else {
            Condition::Any(parts)
        })
    }

    pub(super) fn parts(&self, parts: Parts<'a>) -> impl Iterator<Item = Condition<'a>> + '_ {
        parts
            .children
            .iter()
            .filter_map(move |child| self.read(child, parts.negated))
    }

    fn compares(
        &self,
        subject: StringId,
        is_variable: bool,
        relation: Relation,
        value: &Value,
        negated: bool,
    ) -> Option<Condition<'a>> {
        Some(Condition::Compares(Comparison {
            subject,
            is_variable,
            relation: if negated {
                relation.opposite()
            } else {
                relation
            },
            value: self.operand(value, true)?,
        }))
    }

    /// `check_variable = { x > 5 }` or `{ var = x value = 5 compare = greater_than }`.
    fn variable(&self, children: &[Child], negated: bool) -> Option<Condition<'a>> {
        let mut leaves = Vec::with_capacity(3);
        for child in children {
            match child {
                Child::Comment(_) => {}
                Child::Leaf(idx) => {
                    let leaf = &self.ast.arena.leaves[*idx as usize];
                    if !self.keys.tooltips.contains(&leaf.key.lower) {
                        leaves.push(leaf);
                    }
                }
                Child::LeafValue(_) | Child::ConditionalParam(_) => return None,
            }
        }
        if let [leaf] = leaves[..] {
            let relation = relation(leaf.op)?;
            return self.compares(leaf.key.lower, true, relation, &leaf.value, negated);
        }
        let (mut var, mut value, mut relation) = (None, None, Relation::Equal);
        for leaf in leaves {
            let key = leaf.key.lower;
            if leaf.op != Operator::Equals {
                return None;
            } else if key == self.keys.var {
                let (Value::String(name) | Value::QString(name)) = leaf.value else {
                    return None;
                };
                var = Some(name.lower);
            } else if key == self.keys.value {
                value = Some(&leaf.value);
            } else if key == self.keys.compare {
                let (Value::String(name) | Value::QString(name)) = leaf.value else {
                    return None;
                };
                relation = self.table.with_string(name.lower, named_relation)??;
            } else {
                return None;
            }
        }
        self.compares(var?, true, relation, value?, negated)
    }

    /// `None` for a block, such as a formula.
    fn operand(&self, value: &Value, may_be_date: bool) -> Option<Operand> {
        Some(match value {
            Value::Bool(value) => Operand::Bool(*value),
            Value::Int(value) => Operand::Number(*value as f64),
            Value::Float(value) => Operand::Number(*value),
            Value::String(token) | Value::QString(token) => {
                let date = may_be_date.then(|| self.table.with_string(token.lower, date));
                date.flatten()
                    .flatten()
                    .map_or(Operand::Text(token.lower), Operand::Date)
            }
            Value::Clause(_) => return None,
        })
    }

    /// Whether `goal` is true whenever `fact` is. `false` also when that takes too long to find out.
    pub(super) fn implies(&self, fact: Condition<'a>, goal: Condition<'a>) -> bool {
        self.implies_in(&Cell::new(MAX_STEPS), fact, goal)
    }

    fn implies_in(&self, steps: &Cell<u32>, fact: Condition<'a>, goal: Condition<'a>) -> bool {
        let Some(left) = steps.get().checked_sub(1) else {
            return false;
        };
        steps.set(left);
        let implies = |fact, goal| self.implies_in(steps, fact, goal);
        match goal {
            Condition::All(goals) => {
                return self.parts(goals).all(|goal| implies(fact, goal));
            }
            Condition::Any(goals) if self.parts(goals).any(|goal| implies(fact, goal)) => {
                return true;
            }
            _ => {}
        }
        match (fact, goal) {
            (Condition::All(facts), _) => self.parts(facts).any(|fact| implies(fact, goal)),
            (Condition::Any(facts), _) => self.parts(facts).all(|fact| implies(fact, goal)),
            (Condition::Compares(fact), Condition::Compares(goal)) => fact.implies(goal),
            (
                Condition::Is {
                    trigger,
                    value,
                    negated,
                },
                Condition::Is {
                    trigger: other,
                    value: wanted,
                    negated: unwanted,
                },
            ) => {
                trigger == other
                    && if negated == unwanted {
                        value == wanted
                    } else {
                        value != wanted
                            && match (value, wanted) {
                                (Operand::Bool(_), Operand::Bool(_)) => true,
                                (Operand::Text(a), Operand::Text(b)) => {
                                    !negated
                                        && self.excludes(trigger, a)
                                        && self.excludes(trigger, b)
                                }
                                _ => false,
                            }
                    }
            }
            (
                Condition::Block { child, negated },
                Condition::Block {
                    child: other,
                    negated: unwanted,
                },
            ) => negated == unwanted && self.same(child, other),
            _ => false,
        }
    }

    /// Whether `trigger = value` is false for every other value, as `tag = GER` is.
    fn excludes(&self, trigger: StringId, value: StringId) -> bool {
        let Some(index) = self.index else {
            return false;
        };
        let excludes = |name: &str| {
            if self.keys.one_country.contains(&trigger) {
                // Not for an alias, which the rules list as a tag. It stands for another country.
                let tags = &index.complex_enum_values;
                tags.contains("country_tags", &name.to_ascii_uppercase())
                    && !index.contains("country_tag_alias", name)
            } else {
                trigger == self.keys.has_government && index.contains("ideology", name)
            }
        };
        self.table.with_string(value, excludes) == Some(true)
    }

    /// Whether this is a name that script gives to a scope, such as `event_target:my_target`.
    pub(super) fn is_script_scope(&self, value: Operand) -> bool {
        let is_scope = |name: &str| name.contains(':');
        matches!(value, Operand::Text(name) if self.table.with_string(name, is_scope) == Some(true))
    }

    pub(super) fn reads_variable(&self, condition: Condition<'a>) -> bool {
        let reads = |key: StringId| {
            let reads = |key: &str| {
                key.contains("array")
                    || key.starts_with("var:")
                    || matches!(key, "check_expr" | "meta_trigger")
            };
            self.table.with_string(key, reads) == Some(true)
        };
        match condition {
            Condition::All(parts) | Condition::Any(parts) => {
                self.parts(parts).any(|part| self.reads_variable(part))
            }
            Condition::Is { trigger, value, .. } => reads(trigger) || self.is_script_scope(value),
            Condition::Compares(Comparison {
                is_variable, value, ..
            }) => is_variable || matches!(value, Operand::Text(_)),
            Condition::Block { child, .. } => {
                let Child::Leaf(idx) = child else {
                    return true;
                };
                let leaf = &self.ast.arena.leaves[*idx as usize];
                let Value::Clause(children) = &leaf.value else {
                    return true;
                };
                let mut inside = children.iter().filter_map(|child| self.condition(child));
                leaf.key.lower == self.keys.check_variable
                    || reads(leaf.key.lower)
                    || inside.any(|condition| self.reads_variable(condition))
            }
        }
    }

    /// Whether this can contradict a plain line such as `has_idea = x`, or one like itself. Two
    /// plain lines never do, which makes long lists of names cheap.
    pub(super) fn may_contradict(&self, child: &Child) -> bool {
        let Child::Leaf(idx) = child else {
            return false;
        };
        let leaf = &self.ast.arena.leaves[*idx as usize];
        let (key, keys) = (leaf.key.lower, &self.keys);
        match &leaf.value {
            Value::Clause(_) => {
                [keys.not, keys.or, keys.and, keys.check_variable].contains(&key)
                    || keys.with_tooltip.contains(&key)
            }
            Value::Bool(_) => true,
            _ => {
                leaf.op != Operator::Equals
                    || keys.one_country.contains(&key)
                    || key == keys.has_government
            }
        }
    }

    fn same(&self, one: &Child, other: &Child) -> bool {
        let arena = &self.ast.arena;
        match (one, other) {
            (Child::Leaf(one), Child::Leaf(other)) => {
                let (one, other) = (&arena.leaves[*one as usize], &arena.leaves[*other as usize]);
                one.key.lower == other.key.lower
                    && one.op == other.op
                    && self.same_value(&one.value, &other.value)
            }
            (Child::LeafValue(one), Child::LeafValue(other)) => self.same_value(
                &arena.leaf_values[*one as usize].value,
                &arena.leaf_values[*other as usize].value,
            ),
            _ => false,
        }
    }

    fn same_value(&self, one: &Value, other: &Value) -> bool {
        match (one, other) {
            (Value::Clause(one), Value::Clause(other)) => {
                fn children(all: &[Child]) -> impl Iterator<Item = &Child> {
                    all.iter()
                        .filter(|child| !matches!(child, Child::Comment(_)))
                }
                children(one).count() == children(other).count()
                    && children(one)
                        .zip(children(other))
                        .all(|(one, other)| self.same(one, other))
            }
            (Value::Clause(_), _) | (_, Value::Clause(_)) => false,
            _ => self.operand(one, false) == self.operand(other, false),
        }
    }
}

fn relation(op: Operator) -> Option<Relation> {
    match op {
        Operator::Equals => Some(Relation::Equal),
        Operator::GreaterThan => Some(Relation::Greater),
        Operator::LessThan => Some(Relation::Less),
        // The game has no other operators, see CW278.
        _ => None,
    }
}

/// The values of `compare` in `check_variable`.
fn named_relation(name: &str) -> Option<Relation> {
    Some(match name {
        "less_than" => Relation::Less,
        "less_than_or_equals" => Relation::LessOrEqual,
        "equals" => Relation::Equal,
        "not_equals" => Relation::NotEqual,
        "greater_than_or_equals" => Relation::GreaterOrEqual,
        "greater_than" => Relation::Greater,
        _ => return None,
    })
}

/// Reads `2009.1.1` and `2009.1.1.12`.
fn date(text: &str) -> Option<[u32; 4]> {
    let mut date = [0; 4];
    let mut count = 0;
    for part in text.split('.') {
        *date.get_mut(count)? = part.parse().ok()?;
        count += 1;
    }
    (count >= 3).then_some(date)
}
