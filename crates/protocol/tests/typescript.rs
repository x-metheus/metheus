use std::{env, fmt::Write as _, fs, path::Path};

use metheus_protocol::ProblemBody;
use specta::Types;
use specta_typescript::Typescript;

const UPDATE_COMMAND: &str =
    "UPDATE_PROTOCOL_TYPES=1 cargo test --locked -p metheus-protocol --test typescript";

#[test]
fn problem_types_match_the_checked_in_typescript() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/metheus/src/lib/generated/problems.ts");
    let exported = Typescript::default()
        .header(format!("// Regenerate with {UPDATE_COMMAND}"))
        .export(
            &Types::default().register::<ProblemBody>(),
            specta_serde::Format,
        )
        .expect("export protocol problem types");
    let mut generated = String::new();
    for line in exported.lines() {
        writeln!(generated, "{}", line.trim_end()).expect("write to string");
    }

    if env::var("UPDATE_PROTOCOL_TYPES").as_deref() == Ok("1") {
        fs::create_dir_all(
            path.parent()
                .expect("TypeScript snapshot has a parent directory"),
        )
        .expect("create generated TypeScript directory");
        fs::write(&path, &generated).expect("write generated problem types");
    }
    let checked_in = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "could not read {}: {error}. Run {UPDATE_COMMAND}",
            path.display()
        )
    });
    assert_eq!(
        checked_in.replace("\r\n", "\n"),
        generated,
        "generated problem types are stale. Run {UPDATE_COMMAND}",
    );
}
