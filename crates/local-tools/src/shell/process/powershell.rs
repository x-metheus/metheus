use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use tokio::process::Command;

pub(super) fn command(system_root: &Path, script: &str) -> Command {
    let executable = system_root.join("System32/WindowsPowerShell/v1.0/powershell.exe");
    // Windows PowerShell serializes progress records to CLIXML on redirected stderr.
    let prelude = "$ProgressPreference = 'SilentlyContinue'\n\
                   [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)\n";
    let script: Vec<u8> = prelude
        .encode_utf16()
        .chain(script.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut command = Command::new(executable);
    command.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-OutputFormat",
        "Text",
        "-EncodedCommand",
        &STANDARD.encode(script),
    ]);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructs_noninteractive_powershell_with_utf16le_script() {
        let root = Path::new(r"C:\Windows");
        let command = command(root, "[Console]::WriteLine('café 🐚'); exit $LASTEXITCODE");
        let command = command.as_std();
        assert_eq!(
            command.get_program(),
            root.join("System32/WindowsPowerShell/v1.0/powershell.exe")
        );
        let arguments: Vec<_> = command.get_args().collect();
        assert_eq!(
            arguments[..6],
            [
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-OutputFormat",
                "Text",
                "-EncodedCommand"
            ]
        );
        assert_eq!(arguments.len(), 7);
        let bytes = STANDARD.decode(arguments[6].as_encoded_bytes()).unwrap();
        let utf16: Vec<_> = bytes
            .chunks_exact(2)
            .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
            .collect();
        assert_eq!(
            String::from_utf16(&utf16).unwrap(),
            "$ProgressPreference = 'SilentlyContinue'\n\
             [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)\n\
             [Console]::WriteLine('café 🐚'); exit $LASTEXITCODE"
        );
    }
}
