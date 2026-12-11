use std::{fs, path::Path};

use proc_macro2::{TokenStream, TokenTree};

#[test]
fn daemon_error_calls_declare_an_error_code() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut uncoded = Vec::new();
    for source in [
        "src",
        "../metheus/src-tauri/src",
        "../../crates/agent/src",
        "../../crates/credential-redaction/src",
        "../../crates/daemon-core/src",
        "../../crates/daemon-instance/src",
        "../../crates/egress/src",
        "../../crates/local-tools/src",
        "../../crates/private-fs/src",
        "../../crates/protocol/src",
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
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name == "tests" || name == "tests.rs" || name.ends_with("_tests.rs") {
            continue;
        }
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
    let mut index = 0;
    while index < tokens.len() {
        // Skip #[cfg(test)] items (for example inline unit-test modules).
        if is_cfg_test_attr(&tokens[index..]) {
            index += 2;
            while index < tokens.len() {
                let is_item_end = matches!(&tokens[index], TokenTree::Group(group) if group.delimiter() == proc_macro2::Delimiter::Brace)
                    || punct(&tokens[index], ';');
                index += 1;
                if is_item_end {
                    break;
                }
            }
            continue;
        }
        if let Some([TokenTree::Ident(name), bang, TokenTree::Group(arguments)]) =
            tokens.get(index..index + 3)
            && *name == "error"
            && punct(bang, '!')
            && !has_error_code(arguments.stream())
        {
            uncoded.push(format!("{}:{}", path.display(), name.span().start().line));
        }
        if let TokenTree::Group(group) = &tokens[index] {
            check_macros(group.stream(), path, uncoded);
        }
        index += 1;
    }
}

fn is_cfg_test_attr(tokens: &[TokenTree]) -> bool {
    let Some([hash, TokenTree::Group(bracket)]) = tokens.get(..2) else {
        return false;
    };
    if !punct(hash, '#') || bracket.delimiter() != proc_macro2::Delimiter::Bracket {
        return false;
    }
    let inner: Vec<_> = bracket.stream().into_iter().collect();
    matches!(
        inner.as_slice(),
        [TokenTree::Ident(cfg), TokenTree::Group(args)]
            if *cfg == "cfg"
                && args
                    .stream()
                    .into_iter()
                    .any(|token| matches!(token, TokenTree::Ident(ident) if ident == "test"))
    )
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
