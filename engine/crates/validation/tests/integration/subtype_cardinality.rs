use super::common::{Opts, validate};

/// The fields that are reported as missing from `script`.
fn missing_fields(script: &str) -> Vec<String> {
    let cwt = r#"
types = {
    type[machine] = {
        path = "game/common/machines"
        subtype[plane] = { flies = yes }
        subtype[copy] = { copies = scalar }
    }
}
machine = {
    ## cardinality = 0..1
    flies = yes
    ## cardinality = 0..1
    copies = scalar
    subtype[plane] = {
        ## cardinality = 1..1
        wings = int
        altitude = int
        ## cardinality = 1..1
        engine = int
        ## cardinality = 0..1
        engine = scalar
    }
    subtype[!copy] = {
        ## cardinality = 1..1
        name = scalar
    }
    subtype[copy] = {
        ## cardinality = 0..1
        name = scalar
    }
}
"#;
    validate(cwt, script, &Opts::DEFAULT)
        .into_iter()
        .map(|e| {
            assert_eq!(e.code, Some("CW242"), "{e:?}");
            let field = e.message.split('\'').nth(1);
            field.unwrap_or(&e.message).to_string()
        })
        .collect()
}

#[test]
fn an_explicit_cardinality_makes_a_field_of_the_subtype_required() {
    assert_eq!(
        missing_fields("machine = { name = a flies = yes }"),
        ["wings"]
    );
    assert!(missing_fields("machine = { name = a flies = yes wings = 2 }").is_empty());
    assert!(missing_fields("machine = { name = a }").is_empty());
}

#[test]
fn a_negated_subtype_can_require_a_field() {
    assert_eq!(
        missing_fields("machine = { flies = yes wings = 2 }"),
        ["name"]
    );
    assert!(missing_fields("machine = { copies = a }").is_empty());
    assert!(missing_fields("machine = { copies = a name = b }").is_empty());
}
