use std::{fs, path::Path};

use proc_macro2::{TokenStream, TokenTree};

#[test]
fn daemon_error_calls_declare_an_error_code() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut uncoded = Vec::new();
    for source in [
        "src",
        "../../crates/agent/src",
        "../../crates/daemon-core/src",
    ] {
        check_directory(&crate_dir.join(source), &mut uncoded);
    }
    uncoded.sort();
    assert!(
        uncoded.is_empty(),
        "error! calls missing error_code:\n{}",
        uncoded.join("\n")
    );
}

fn check_directory(directory: &Path, uncoded: &mut Vec<String>) {
    for entry in fs::read_dir(directory).expect("read daemon source directory") {
        let entry = entry.expect("read daemon source directory entry");
        let path = entry.path();
        if path.is_dir() {
            check_directory(&path, uncoded);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let source = fs::read_to_string(&path).expect("read daemon Rust source");
            let tokens = source
                .parse()
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            check_macros(tokens, &path, uncoded);
        }
    }
}

fn check_macros(tokens: TokenStream, path: &Path, uncoded: &mut Vec<String>) {
    let tokens: Vec<_> = tokens.into_iter().collect();
    for window in tokens.windows(3) {
        if let [TokenTree::Ident(name), bang, TokenTree::Group(arguments)] = window
            && *name == "error"
            && punct(bang, '!')
            && !has_error_code(arguments.stream())
        {
            uncoded.push(format!("{}:{}", path.display(), name.span().start().line));
        }
    }
    for token in tokens {
        if let TokenTree::Group(group) = token {
            check_macros(group.stream(), path, uncoded);
        }
    }
}

fn has_error_code(arguments: TokenStream) -> bool {
    let tokens: Vec<_> = arguments.into_iter().collect();
    tokens.split(|token| punct(token, ',')).any(|field| {
        matches!(field.first(), Some(TokenTree::Ident(name)) if *name == "error_code")
            && field.get(1).is_none_or(|token| punct(token, '='))
    })
}

fn punct(token: &TokenTree, character: char) -> bool {
    matches!(token, TokenTree::Punct(token) if token.as_char() == character)
}
