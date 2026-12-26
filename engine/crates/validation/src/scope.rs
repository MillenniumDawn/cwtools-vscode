use cwtools_game::constants::Game;
use cwtools_game::scope_engine::{SCOPE_ANY, ScopeContext, ScopeId, ScopeResult};
use cwtools_game::scope_registry::{DataSource, ScopeRegistry};
use cwtools_rules::rules_types::*;

use crate::common::{ValidationError, looks_like_data_ref};
use crate::resolve::find_type_rule_opts;
use cwtools_error_codes as error_codes;

pub(crate) fn build_scope_registry(ruleset: &RuleSet, game: Game) -> ScopeRegistry {
    ScopeRegistry::from_config(&ruleset.scope_inputs, &ruleset.link_inputs, game)
}

pub fn scope_matches_required(
    current: ScopeId,
    registry: &ScopeRegistry,
    required: &[String],
) -> bool {
    if required.is_empty() {
        return true;
    }
    if required
        .iter()
        .any(|s| s.eq_ignore_ascii_case("any") || s.eq_ignore_ascii_case("all"))
    {
        return true;
    }
    if current == SCOPE_ANY {
        return true;
    }
    if registry.is_empty() {
        return true;
    }
    required.iter().any(|r| {
        registry
            .id_of(r)
            .is_some_and(|rid| registry.is_subscope_or_eq(current, rid))
    })
}

pub(crate) fn scope_target_error(
    ctx: &mut ScopeContext,
    value: &str,
    expected: &[String],
    data: ScopeData,
    is_variable: impl Fn(&str) -> bool,
    pos: cwtools_parser::ast::SourceRange,
    file_path: &crate::FilePath,
) -> Option<ValidationError> {
    if value.is_empty() || value.contains('$') {
        return None;
    }
    let reg = ctx.registry.as_ref();
    if reg.is_empty() {
        return None;
    }
    if expected.iter().any(|s| {
        !s.eq_ignore_ascii_case("any") && !s.eq_ignore_ascii_case("all") && reg.id_of(s).is_none()
    }) {
        return None;
    }
    let result = match data.scope_of(reg, value) {
        Some(scope) => ScopeResult::NewScope {
            scope,
            ignore_keys: Vec::new(),
        },
        None => {
            // Probe the live context and put it back, rather than cloning its stacks.
            let saved = ctx.save();
            let depth = ctx.scope_depth();
            let result = ctx.change_scope(value);
            let is_keyword = ctx.scope_depth() == depth;
            ctx.restore(saved);
            // `NOR` keeps the scope as a block, but as a value it is Norway.
            if is_keyword && matches!(result, ScopeResult::NewScope { .. }) {
                return None;
            }
            result
        }
    };
    let reg = ctx.registry.as_ref();
    let (code, message) = match result {
        ScopeResult::WrongScope {
            command,
            current,
            expected: exp,
        } => {
            let exp_names: Vec<String> = exp.iter().map(|s| reg.name_of(*s)).collect();
            let code = &error_codes::CW245_ERROR_IN_TARGET;
            (
                code,
                code.format(&[&command, &reg.name_of(current), &exp_names.join(" or ")]),
            )
        }
        ScopeResult::NewScope { scope, .. }
            if !expected.is_empty() && !scope_matches_required(scope, reg, expected) =>
        {
            let code = &error_codes::CW243_TARGET_WRONG_SCOPE;
            (
                code,
                code.format(&[value, &reg.name_of(scope), &expected.join(" or ")]),
            )
        }
        // A variable holding a scope is a target too: `state = GER.my_state`. An unknown tag
        // is reported on its own.
        ScopeResult::NotFound if !is_variable(value) && !looks_like_data_ref(value) => {
            let code = &error_codes::CW244_INVALID_TARGET;
            (code, code.format(&[value, &expected.join(" or ")]))
        }
        _ => return None,
    };
    Some(
        ValidationError::from_code_with(
            code,
            code.severity,
            file_path,
            pos.start.line,
            pos.start.col,
            message,
        )
        .with_end(pos.end),
    )
}

/// Where an object's matched subtypes say its scope starts.
#[derive(Clone, Copy, Default)]
pub(crate) struct SubtypeScope<'a> {
    /// `push_scope` on the type's own `subtype[...]`.
    pub(crate) push: Option<&'a str>,
    /// Options on the rule body's `subtype[...]`, when they set a scope.
    pub(crate) body: Option<&'a Options>,
}

pub(crate) fn seed_root_scope(
    ctx: &mut ScopeContext,
    type_def: &TypeDefinition,
    subtype: SubtypeScope,
    node_key: Option<&str>,
    ruleset: &RuleSet,
    game: Option<Game>,
) {
    if let Some(ps) = subtype.push {
        seed_root_from_push(ctx, ps);
        return;
    }
    let root_opts = subtype
        .body
        .or_else(|| find_type_rule_opts(&type_def.name, ruleset));
    if let Some(push) = root_opts.and_then(|o| o.push_scope.as_deref()) {
        seed_root_from_push(ctx, push);
    } else if let Some(replace) = root_opts.and_then(|o| o.replace_scopes.as_ref()) {
        apply_replace_scopes(ctx, replace, game);
    } else if let Some(k) = node_key {
        let before = ctx.scope_depth();
        ctx.change_scope(k);
        if ctx.scope_depth() == before && looks_like_data_ref(k) {
            ctx.push_scope(SCOPE_ANY);
        }
    }
}

fn seed_root_from_push(ctx: &mut ScopeContext, push: &str) {
    let first = push
        .trim_matches(|c: char| c == '{' || c == '}' || c.is_whitespace())
        .split_whitespace()
        .next()
        .unwrap_or(push);
    match ctx.registry.id_of(first) {
        Some(id) => {
            ctx.root = id;
            ctx.scopes.clear();
            ctx.scopes.push(id);
        }
        None => {
            ctx.change_scope(push);
        }
    }
}

pub(crate) fn push_named_scope(ctx: &mut ScopeContext, push: &str) {
    let first = push
        .trim_matches(|c: char| c == '{' || c == '}' || c.is_whitespace())
        .split_whitespace()
        .next()
        .unwrap_or(push);
    match ctx.registry.id_of(first) {
        Some(id) => ctx.push_scope(id),
        None => {
            ctx.change_scope(push);
        }
    }
}

/// What a rule takes the key of a block for.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum BlockKey {
    /// The name of a scope: `25` is a state and `GER` a country.
    Scope,
    /// The field's own name.
    Field,
    /// A number or a name from the data, such as the weight `25` in `random_list`.
    Data,
}

impl BlockKey {
    pub(crate) fn of(left: &NewField) -> Self {
        match left {
            NewField::AliasField(_) | NewField::ScopeField(_) | NewField::ScopeGroupField(_) => {
                Self::Scope
            }
            NewField::SpecificField(_) => Self::Field,
            _ => Self::Data,
        }
    }
}

/// Enter the scope of the block that `key` opens.
pub(crate) fn enter_block_scope(
    ctx: &mut ScopeContext,
    key: &str,
    role: BlockKey,
    opts: &Options,
    game: Option<Game>,
    type_index: Option<&cwtools_index::TypeIndex>,
) {
    let is_reference = role != BlockKey::Data && key.contains(':');
    if let Some(push) = opts.push_scope.as_ref().filter(|_| !is_reference) {
        push_named_scope(ctx, push);
    } else if role != BlockKey::Data {
        let before = ctx.scope_depth();
        let result = ctx.change_scope(key);
        if ctx.scope_depth() == before {
            let scope = match role {
                BlockKey::Scope => {
                    unlinked_scope(&ctx.registry, key, &result, ScopeData { game, type_index })
                }
                _ => is_reference.then_some(SCOPE_ANY),
            };
            if let Some(scope) = scope {
                ctx.push_scope(scope);
            }
        }
    }
    if let Some(ref replace) = opts.replace_scopes {
        apply_replace_scopes(ctx, replace, game);
    }
}

/// The names that are a scope by themselves, without a link.
#[derive(Clone, Copy)]
pub(crate) struct ScopeData<'a> {
    pub(crate) game: Option<Game>,
    pub(crate) type_index: Option<&'a cwtools_index::TypeIndex>,
}

impl ScopeData<'_> {
    /// `25` is a state, `GER` a country and `GER_angela_merkel` a character.
    fn scope_of(&self, registry: &ScopeRegistry, name: &str) -> Option<ScopeId> {
        if self.game == Some(Game::Hoi4)
            && !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_digit())
            && let Some(state) = registry.id_of("state")
        {
            return Some(state);
        }
        let index = self.type_index?;
        let (_, scope) = registry
            .data_links
            .iter()
            .find(|(source, _)| match source {
                DataSource::Type(t) => index.contains(t, name),
                DataSource::Enum(e) => index.complex_enum_values.contains(e, name),
                DataSource::ValueSet(v) => index.value_set_values.contains(v, name),
            })?;
        Some(*scope)
    }
}

/// The scope that `key` opens although no link has that name. `None` where the block keeps
/// the scope it is in.
fn unlinked_scope(
    registry: &ScopeRegistry,
    key: &str,
    result: &ScopeResult,
    data: ScopeData,
) -> Option<ScopeId> {
    // `OR` and `NOT` keep the scope. So does `NOR`, but here that is Norway.
    let norway = key == "NOR" && matches!(data.game, Some(Game::Hoi4 | Game::Eu4));
    if matches!(result, ScopeResult::NewScope { .. }) && !norway {
        return None;
    }
    data.scope_of(registry, key).or_else(|| {
        let known =
            looks_like_data_ref(key) || data.type_index.is_some_and(|i| i.is_any_instance(key));
        known.then_some(SCOPE_ANY)
    })
}

pub(crate) fn apply_replace_scopes(
    ctx: &mut ScopeContext,
    replace: &ReplaceScopes,
    game: Option<Game>,
) {
    if game.is_some() {
        ctx.apply_replace_scope(
            replace.root.as_deref(),
            replace.this.as_deref(),
            &replace.froms,
            &replace.prevs,
        );
    }
}
