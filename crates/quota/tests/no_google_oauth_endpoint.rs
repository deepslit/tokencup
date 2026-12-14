use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use walkdir::WalkDir;

#[test]
fn google_oauth_endpoints_are_absent_from_source() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut matches = Vec::new();
    for root in ["crates", "apps/desktop/src-tauri/src"] {
        for entry in WalkDir::new(workspace.join(root))
            .into_iter()
            .filter_entry(|entry| {
                !matches!(
                    entry.file_name().to_str(),
                    Some("tests" | "benches" | "target")
                )
            })
        {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error)
                    if error.depth() > 0
                        && error
                            .io_error()
                            .is_some_and(|io| io.kind() == ErrorKind::NotFound) =>
                {
                    continue;
                }
                Err(error) => panic!("could not walk source tree: {error}"),
            };
            let path = entry.path();
            if !entry.file_type().is_file()
                || !matches!(
                    path.extension().and_then(|ext| ext.to_str()),
                    Some("rs" | "sql")
                )
                || matches!(
                    entry.file_name().to_str(),
                    Some("tests.rs" | "contract_tests.rs")
                )
            {
                continue;
            }
            let source = match fs::read_to_string(path) {
                Ok(source) => source,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => panic!("could not read {}: {error}", path.display()),
            };
            for (line, text) in source.lines().enumerate() {
                if text.contains("googleapis.com") || text.contains("loadCodeAssist") {
                    matches.push(format!(
                        "{}:{}",
                        path.strip_prefix(&workspace).unwrap().display(),
                        line + 1
                    ));
                }
            }
        }
    }
    assert!(
        matches.is_empty(),
        "Google OAuth endpoint in {}",
        matches.join(", ")
    );
}
