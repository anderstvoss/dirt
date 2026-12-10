use super::*;
use crate::manifest::{Entry, EntryKind, EntryMetadata, ManifestBuilder};

fn path(components: &[&[u8]]) -> EntryPath {
    EntryPath::new(components.iter().map(|name| name.to_vec()).collect()).unwrap()
}

fn manifest<'a>(paths: impl IntoIterator<Item = &'a [&'a [u8]]>) -> Manifest {
    let mut builder = ManifestBuilder::default();
    for components in paths {
        builder.push(Entry {
            path: path(components),
            kind: EntryKind::Directory,
            metadata: EntryMetadata::default(),
        });
    }
    builder.build().unwrap()
}

const ASCII: NamingRules = NamingRules {
    comparison: NameComparison::AsciiCaseInsensitive,
    require_utf8: false,
};

#[test]
fn groups_all_ascii_case_variants_under_the_same_parent() {
    let input = manifest([&[b"Readme" as &[u8]][..], &[b"README"], &[b"readme"]]);
    assert!(check_names(&input, NamingRules::default()).is_empty());
    let before = input.clone();
    assert_eq!(
        check_names(&input, ASCII),
        [NameProblem::Collision {
            paths: vec![
                &path(&[b"README"]),
                &path(&[b"Readme"]),
                &path(&[b"readme"])
            ]
        }]
    );
    assert_eq!(input, before);
}

#[test]
fn case_pairs_in_different_directories_do_not_collide() {
    let input = manifest([
        &[b"a", b"Readme" as &[u8]][..],
        &[b"b", b"README"],
        &[b"a"],
        &[b"b"],
    ]);
    assert!(check_names(&input, ASCII).is_empty());
}

#[test]
fn reports_utf8_only_when_required_and_checks_the_invalid_names_for_collisions() {
    let input = manifest([&[b"\xffa" as &[u8]][..], &[b"\xffA"]]);
    assert!(check_names(&input, NamingRules::default()).is_empty());
    let upper = path(&[b"\xffA"]);
    let lower = path(&[b"\xffa"]);
    let collision = NameProblem::Collision {
        paths: vec![&upper, &lower],
    };
    assert_eq!(check_names(&input, ASCII), std::slice::from_ref(&collision));
    assert_eq!(
        check_names(
            &input,
            NamingRules {
                require_utf8: true,
                ..ASCII
            }
        ),
        [
            NameProblem::InvalidUtf8 {
                path: &path(&[b"\xffA"])
            },
            collision,
            NameProblem::InvalidUtf8 {
                path: &path(&[b"\xffa"])
            },
        ]
    );
}

#[test]
fn preserves_normalization_pairs_and_reports_unsupported_unicode_check() {
    let input = manifest([&["é".as_bytes()][..], &["e\u{301}".as_bytes()]]);
    for comparison in [
        NameComparison::ExactBytes,
        NameComparison::AsciiCaseInsensitive,
    ] {
        assert!(
            check_names(
                &input,
                NamingRules {
                    comparison,
                    require_utf8: true
                }
            )
            .is_empty()
        );
    }
    let comparison = NameComparison::UnicodeCasefoldNormalization;
    let rules = NamingRules {
        comparison,
        require_utf8: true,
    };
    assert_eq!(
        check_names(&input, rules),
        [NameProblem::UnsupportedCheck(comparison)]
    );

    let invalid = manifest([&[b"\xff" as &[u8]][..]]);
    assert_eq!(
        check_names(&invalid, rules),
        [
            NameProblem::UnsupportedCheck(comparison),
            NameProblem::InvalidUtf8 {
                path: &path(&[b"\xff"])
            }
        ]
    );
}

#[test]
fn problems_have_deterministic_raw_path_order() {
    let paths: [&[&[u8]]; 5] = [&[b"BAD\xff"], &[b"Z"], &[b"b"], &[b"B"], &[b"z"]];
    let forward = manifest(paths);
    let reverse = manifest(paths.into_iter().rev());
    let rules = NamingRules {
        require_utf8: true,
        ..ASCII
    };
    let problems = check_names(&forward, rules);
    assert_eq!(problems, check_names(&reverse, rules));
    assert_eq!(
        problems,
        [
            NameProblem::Collision {
                paths: vec![&path(&[b"B"]), &path(&[b"b"])]
            },
            NameProblem::InvalidUtf8 {
                path: &path(&[b"BAD\xff"])
            },
            NameProblem::Collision {
                paths: vec![&path(&[b"Z"]), &path(&[b"z"])]
            },
        ]
    );
}
