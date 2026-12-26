//! Scope engine: the live scope-transition machine.

mod engine;

pub use engine::{
    SCOPE_ANY, SCOPE_INVALID, SavedContext, ScopeContext, ScopeId, ScopeLink, ScopeResult,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::Game;
    use crate::scope_registry::{LinkInput, ScopeInput, ScopeRegistry};
    use std::sync::Arc;

    fn stl_ctx() -> ScopeContext {
        // Every game's hardcoded scope table is gone (#373), so `ScopeContext::new`
        // builds an empty registry regardless of `Game::Stellaris` here — these
        // ids are opaque stack markers exercising PREV/FROM/ROOT mechanics, not
        // real scope resolution.
        ScopeContext::new(Game::Stellaris, ScopeId(200))
    }

    /// Small EU4-shaped config fixture: Country/Province scopes plus `owner`
    /// (Province -> Country) and `capital` (Country -> Province) links, enough
    /// to exercise the link-resolution tests below without the deleted
    /// hardcoded EU4 table.
    fn eu4_registry() -> Arc<ScopeRegistry> {
        let scopes = vec![
            ScopeInput {
                name: "Country".to_string(),
                aliases: vec!["country".to_string()],
                is_subscope_of: Vec::new(),
            },
            ScopeInput {
                name: "Province".to_string(),
                aliases: vec!["province".to_string()],
                is_subscope_of: Vec::new(),
            },
        ];
        let links = vec![
            LinkInput {
                name: "owner".to_string(),
                output_scope: Some("country".to_string()),
                input_scopes: vec!["province".to_string()],
                prefix: None,
                from_data: false,
                data_source: Vec::new(),
                is_value: false,
            },
            LinkInput {
                name: "capital".to_string(),
                output_scope: Some("province".to_string()),
                input_scopes: vec!["country".to_string()],
                prefix: None,
                from_data: false,
                data_source: Vec::new(),
                is_value: false,
            },
        ];
        Arc::new(ScopeRegistry::from_config(&scopes, &links, Game::Eu4))
    }

    // ── PREV chain tests ──────────────────────────────────────────────────────

    #[test]
    fn prev_single() {
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(203)); // now: [200, 203]
        let res = ctx.change_scope("prev");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(200),
                ignore_keys: vec![]
            }
        );
        // Stack after PREV: [200, 200] (hopped back to 200)
        assert_eq!(ctx.current(), ScopeId(200));
    }

    #[test]
    fn prevprev() {
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(203)); // [200, 203]
        ctx.push_scope(ScopeId(202)); // [200, 203, 202]
        let res = ctx.change_scope("prevprev");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(200),
                ignore_keys: vec![]
            }
        );
    }

    #[test]
    fn prevprevprev() {
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(203));
        ctx.push_scope(ScopeId(202));
        ctx.push_scope(ScopeId(204));
        let res = ctx.change_scope("prevprevprev");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(200),
                ignore_keys: vec![]
            }
        );
    }

    #[test]
    fn prevprevprevprev() {
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(203));
        ctx.push_scope(ScopeId(202));
        ctx.push_scope(ScopeId(204));
        ctx.push_scope(ScopeId(205));
        let res = ctx.change_scope("prevprevprevprev");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(200),
                ignore_keys: vec![]
            }
        );
    }

    #[test]
    fn prev_in_a_prev_block_is_the_scope_around_it() {
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(203));
        ctx.push_scope(ScopeId(202));
        for (key, scope) in [
            ("prev", 203),
            ("prev", 202),
            ("prevprev", 202),
            ("prev", 202),
        ] {
            ctx.change_scope(key);
            assert_eq!(ctx.current(), ScopeId(scope), "{key}: {:?}", ctx.scopes);
        }
    }

    #[test]
    fn each_prev_in_a_chain_goes_one_level_further_up() {
        for (key, scope) in [
            ("PREV", 204),
            ("PREV.PREV", 202),
            ("prev.prev.prev", 203),
            ("prevprev.prev", 203),
            ("PREV.PREVPREV", 203),
            ("prev_prev.prev", 203),
            ("PREV.PREV.ROOT", 200),
        ] {
            let mut ctx = stl_ctx();
            for id in [203, 202, 204, 205] {
                ctx.push_scope(ScopeId(id));
            }
            ctx.change_scope(key);
            assert_eq!(ctx.current(), ScopeId(scope), "{key}");
            // The chain is one block, so one step leads back out of it.
            ctx.change_scope("prev");
            assert_eq!(ctx.current(), ScopeId(205), "{key}");
        }
    }

    // ── replace_scope PREV chain ordering (#1243) ─────────────────────────────

    #[test]
    fn replace_scope_prev_sits_below_current() {
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(205));
        ctx.apply_replace_scope(None, None, &[], &["201".to_string()]);
        assert_eq!(ctx.scopes, vec![ScopeId(201), ScopeId(205)]);
        assert_eq!(ctx.root, ScopeId(200));
        let res = ctx.change_scope("prev");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(201),
                ignore_keys: vec![]
            }
        );
    }

    #[test]
    fn replace_scope_prevprev_order() {
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(205));
        ctx.apply_replace_scope(None, None, &[], &["201".to_string(), "202".to_string()]);
        assert_eq!(ctx.scopes, vec![ScopeId(202), ScopeId(201), ScopeId(205)]);

        let mut fresh_ctx = stl_ctx();
        fresh_ctx.push_scope(ScopeId(205));
        fresh_ctx.apply_replace_scope(None, None, &[], &["201".to_string(), "202".to_string()]);
        let res = fresh_ctx.change_scope("prevprev");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(202),
                ignore_keys: vec![]
            }
        );

        let res = ctx.change_scope("prev");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(201),
                ignore_keys: vec![]
            }
        );
    }

    #[test]
    fn replace_scope_three_prevs_deepest_first() {
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(205));
        ctx.apply_replace_scope(
            None,
            None,
            &[],
            &["201".to_string(), "202".to_string(), "203".to_string()],
        );
        assert_eq!(
            ctx.scopes,
            vec![ScopeId(203), ScopeId(202), ScopeId(201), ScopeId(205)]
        );
        let res = ctx.change_scope("prevprevprev");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(203),
                ignore_keys: vec![]
            }
        );
    }

    #[test]
    fn replace_scope_four_prevs_deepest_first() {
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(205));
        ctx.apply_replace_scope(
            None,
            None,
            &[],
            &[
                "201".to_string(),
                "202".to_string(),
                "203".to_string(),
                "204".to_string(),
            ],
        );
        assert_eq!(
            ctx.scopes,
            vec![
                ScopeId(204),
                ScopeId(203),
                ScopeId(202),
                ScopeId(201),
                ScopeId(205)
            ]
        );
        let res = ctx.change_scope("prevprevprevprev");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(204),
                ignore_keys: vec![]
            }
        );
    }

    #[test]
    fn replace_scope_keeps_current_and_root() {
        // prevs land below the current frame; root moves only when named.
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(205));
        ctx.apply_replace_scope(
            Some("201"),
            None,
            &[],
            &["202".to_string(), "203".to_string()],
        );
        assert_eq!(ctx.scopes, vec![ScopeId(203), ScopeId(202), ScopeId(205)]);
        assert_eq!(ctx.root, ScopeId(201));

        // Without prevs the stack is left alone, current frame included.
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(205));
        ctx.apply_replace_scope(None, None, &[], &[]);
        assert_eq!(ctx.scopes, vec![ScopeId(200), ScopeId(205)]);
        assert_eq!(ctx.root, ScopeId(200));
    }

    #[test]
    fn replace_scope_preserves_sparse_depths() {
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(205));
        ctx.apply_replace_scope(
            None,
            None,
            &[String::new(), "201".into(), String::new(), "203".into()],
            &[String::new(), String::new(), "202".into()],
        );
        assert_eq!(
            ctx.from,
            vec![SCOPE_ANY, ScopeId(201), SCOPE_ANY, ScopeId(203)]
        );
        assert_eq!(
            ctx.scopes,
            vec![ScopeId(202), SCOPE_ANY, SCOPE_ANY, ScopeId(205)]
        );
        assert_eq!(ctx.get_from(2), ScopeId(201));
        assert_eq!(ctx.get_from(4), ScopeId(203));
        assert_eq!(ctx.get_from(1), SCOPE_ANY);
        assert_eq!(
            ctx.change_scope("prevprevprev"),
            ScopeResult::NewScope {
                scope: ScopeId(202),
                ignore_keys: vec![],
            }
        );
    }

    // ── FROM chain tests ──────────────────────────────────────────────────────

    #[test]
    fn from_basic() {
        let mut ctx = stl_ctx();
        ctx.from.push(ScopeId(203)); // FROM = Planet
        let res = ctx.change_scope("from");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(203),
                ignore_keys: vec![]
            }
        );
    }

    #[test]
    fn fromfrom() {
        let mut ctx = stl_ctx();
        ctx.from.push(ScopeId(203));
        ctx.from.push(ScopeId(202)); // FROMFROM = System
        let res = ctx.change_scope("fromfrom");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(202),
                ignore_keys: vec![]
            }
        );
    }

    #[test]
    fn fromfromfrom() {
        let mut ctx = stl_ctx();
        ctx.from.push(ScopeId(203));
        ctx.from.push(ScopeId(202));
        ctx.from.push(ScopeId(204)); // FROMFROMFROM = Ship
        let res = ctx.change_scope("fromfromfrom");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(204),
                ignore_keys: vec![]
            }
        );
    }

    #[test]
    fn fromfromfromfrom() {
        let mut ctx = stl_ctx();
        ctx.from.push(ScopeId(203));
        ctx.from.push(ScopeId(202));
        ctx.from.push(ScopeId(204));
        ctx.from.push(ScopeId(205)); // FROMFROMFROMFROM = Fleet
        let res = ctx.change_scope("fromfromfromfrom");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(205),
                ignore_keys: vec![]
            }
        );
    }

    #[test]
    fn from_missing_returns_anyscope() {
        let mut ctx = stl_ctx();
        // No FROM set — should fall back to SCOPE_ANY
        let res = ctx.change_scope("from");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: SCOPE_ANY,
                ignore_keys: vec![]
            }
        );
    }

    // ── Dotted key tests ──────────────────────────────────────────────────────

    #[test]
    fn dotted_owner_capital() {
        // EU4: Province → owner (Country) → capital (Province)
        let reg = eu4_registry();
        let province = reg.id_of("province").expect("province resolves");
        let mut ctx = ScopeContext::from_registry(reg, province); // start in Province
        let res = ctx.change_scope("owner.capital");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: province,
                ignore_keys: vec![]
            }
        );
    }

    /// The scope that `key` leads to where FROM is 203, the next FROM 202 and the last one 204.
    fn scope_behind(key: &str) -> ScopeId {
        let mut ctx = stl_ctx();
        ctx.from = vec![ScopeId(203), ScopeId(202), ScopeId(204)];
        match ctx.change_scope(key) {
            ScopeResult::NewScope { scope, .. } => scope,
            other => panic!("{key}: {other:?}"),
        }
    }

    #[test]
    fn each_from_in_a_chain_goes_one_further() {
        for (key, scope) in [
            ("FROM", ScopeId(203)),
            ("FROM.FROM", ScopeId(202)),
            ("From.from.FROM", ScopeId(204)),
            ("FROM.FROM.FROM.FROM", SCOPE_ANY),
            ("ROOT.FROM.FROM", ScopeId(202)),
            ("FROMFROM.FROM", ScopeId(204)),
            ("FROM.THIS.FROM", ScopeId(203)),
        ] {
            assert_eq!(scope_behind(key), scope, "{key}");
        }
    }

    #[test]
    fn dotted_single_segment_same_as_plain() {
        let reg = eu4_registry();
        let country = reg.id_of("country").expect("country resolves");
        let mut ctx_dot = ScopeContext::from_registry(reg.clone(), country);
        let mut ctx_plain = ScopeContext::from_registry(reg, country);
        let r1 = ctx_dot.change_scope("owner");
        let r2 = ctx_plain.change_scope("owner");
        assert_eq!(r1, r2);
    }

    // ── Prefix tests ──────────────────────────────────────────────────────────

    #[test]
    fn event_target_prefix_anyscope() {
        let mut ctx = stl_ctx();
        let res = ctx.change_scope("event_target:my_target");
        assert_eq!(res, ScopeResult::AnyScope);
    }

    #[test]
    fn parameter_prefix_anyscope() {
        let mut ctx = stl_ctx();
        let res = ctx.change_scope("parameter:x");
        assert_eq!(res, ScopeResult::AnyScope);
    }

    #[test]
    fn scope_prefix_anyscope() {
        let mut ctx = stl_ctx();
        let res = ctx.change_scope("scope:my_scope");
        assert_eq!(res, ScopeResult::AnyScope);
    }

    #[test]
    fn hidden_prefix_stripped() {
        // `hidden:owner` in an EU4 Province should resolve like plain `owner`.
        let reg = eu4_registry();
        let province = reg.id_of("province").expect("province resolves");
        let country = reg.id_of("country").expect("country resolves");
        let mut ctx = ScopeContext::from_registry(reg, province);
        let res = ctx.change_scope("hidden:owner");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: country,
                ignore_keys: vec![]
            }
        );
    }

    // ── Meta scope tests ──────────────────────────────────────────────────────

    #[test]
    fn root_returns_root() {
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(203));
        let res = ctx.change_scope("root");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(200),
                ignore_keys: vec![]
            }
        );
    }

    #[test]
    fn this_returns_current() {
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(203));
        let res = ctx.change_scope("this");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(203),
                ignore_keys: vec![]
            }
        );
    }

    // ── Save / restore tests ──────────────────────────────────────────────────

    #[test]
    fn save_restore_roundtrip() {
        let mut ctx = stl_ctx();
        ctx.push_scope(ScopeId(203));
        ctx.from.push(ScopeId(202));
        let saved = ctx.save();
        ctx.push_scope(ScopeId(204));
        ctx.restore(saved);
        assert_eq!(ctx.current(), ScopeId(203));
        assert_eq!(ctx.from, vec![ScopeId(202)]);
    }

    // ── Game-specific link tests ──────────────────────────────────────────────

    #[test]
    fn hoi4_state_owner() {
        // HOI4 is config-driven: build a minimal registry (state -> owner ->
        // country) instead of the removed hardcoded table.
        let mut reg = ScopeRegistry::default();
        reg.links.insert(
            "owner".to_string(),
            ScopeLink {
                valid_scopes: vec![ScopeId(101)],
                target: Some(ScopeId(100)),
                ignore_keys: vec![],
            },
        );
        let mut ctx = ScopeContext::from_registry(Arc::new(reg), ScopeId(101)); // State
        let res = ctx.change_scope("owner");
        assert!(matches!(
            res,
            ScopeResult::NewScope {
                scope: ScopeId(100),
                ..
            }
        ));
    }

    #[test]
    fn stellaris_planet_owner() {
        // Small Stellaris-shaped fixture: Planet -> owner -> Country.
        let scopes = vec![
            ScopeInput {
                name: "Country".to_string(),
                aliases: vec!["country".to_string()],
                is_subscope_of: Vec::new(),
            },
            ScopeInput {
                name: "Planet".to_string(),
                aliases: vec!["planet".to_string()],
                is_subscope_of: Vec::new(),
            },
        ];
        let links = vec![LinkInput {
            name: "owner".to_string(),
            output_scope: Some("country".to_string()),
            input_scopes: vec!["planet".to_string()],
            prefix: None,
            from_data: false,
            data_source: Vec::new(),
            is_value: false,
        }];
        let reg = Arc::new(ScopeRegistry::from_config(&scopes, &links, Game::Stellaris));
        let planet = reg.id_of("planet").expect("planet resolves");
        let country = reg.id_of("country").expect("country resolves");
        let mut ctx = ScopeContext::from_registry(reg, planet);
        let res = ctx.change_scope("owner");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: country,
                ignore_keys: vec![]
            }
        );
    }

    #[test]
    fn eu4_province_owner_gives_country() {
        let reg = eu4_registry();
        let province = reg.id_of("province").expect("province resolves");
        let country = reg.id_of("country").expect("country resolves");
        let mut ctx = ScopeContext::from_registry(reg, province);
        let res = ctx.change_scope("owner");
        assert_eq!(
            res,
            ScopeResult::NewScope {
                scope: country,
                ignore_keys: vec![]
            }
        );
    }
}
