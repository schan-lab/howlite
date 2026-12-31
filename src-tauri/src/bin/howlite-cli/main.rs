//! Notes from the command line, and for AI agents over MCP.
//!
//! Uses the vault code directly instead of the app library, which would load the whole
//! GUI stack. It never syncs: the running app picks up changes like those of any program.

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod mcp;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod notes;
#[allow(dead_code)]
#[path = "../../vault.rs"]
mod vault;

#[cfg(any(target_os = "android", target_os = "ios"))]
fn main() {}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn main() -> std::process::ExitCode {
    desktop::main()
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod desktop {
    use crate::mcp;
    use crate::notes::{Failure, Notes};
    use serde_json::{Value, json};
    use std::io::{self, Read, Write};
    use std::path::PathBuf;
    use std::process::ExitCode;

    const HELP: &str = "\
Read and write Howlite notes.

Usage: howlite-cli [--vault DIR] [--json] COMMAND

  list                       List all notes
  search TEXT                Find notes by name or content, ignoring case
  read PATH                  Print a note (--json adds its hash)
  create PATH                Create a note from standard input
  append PATH                Add standard input to the end of a note
  edit PATH OLD NEW          Replace a passage that occurs exactly once
  write PATH --expect HASH   Replace a whole note from standard input, if it still has
                             the hash that read --json showed
  mcp                        Serve the same operations to AI agents over MCP (stdio)

PATH is relative to the vault, for example diary/today.md; .md may be left out.
The vault is --vault, else $HOWLITE_VAULT, else the folder open in the app.
Exit codes: 0 done, 1 failed, 2 wrong usage, 3 the note has changed.
";

    struct Args {
        vault: Option<PathBuf>,
        json: bool,
        expect: Option<String>,
        words: Vec<String>,
    }

    fn parse(args: impl Iterator<Item = String>) -> Result<Args, String> {
        let mut args = args;
        let mut out = Args { vault: None, json: false, expect: None, words: Vec::new() };
        let mut options = true;
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or(format!("{arg} needs a value"));
            match arg.as_str() {
                "--" if options => options = false,
                "--vault" if options => out.vault = Some(value()?.into()),
                "--expect" if options => out.expect = Some(value()?),
                "--json" if options => out.json = true,
                "-h" | "--help" if options => out.words = vec!["help".into()],
                _ if options && arg.starts_with("--") => return Err(format!("unknown option {arg}")),
                _ => out.words.push(arg),
            }
        }
        Ok(out)
    }

    fn stdin() -> Result<String, Failure> {
        let mut text = String::new();
        io::stdin().read_to_string(&mut text).map_err(|e| Failure::Other(format!("standard input: {e}")))?;
        Ok(text)
    }

    /// The answer as JSON, and as plain text.
    fn run(args: &Args) -> Result<Option<(Value, String)>, Failure> {
        let words: Vec<&str> = args.words.iter().map(String::as_str).collect();
        let open = || Notes::open(args.vault.clone());
        let saved = |hash: String| (json!({ "hash": hash }), String::new());
        Ok(Some(match (words.as_slice(), &args.expect) {
            (["list"], None) => {
                let notes = open()?.list()?;
                let text = notes.iter().map(|n| format!("{n}\n")).collect();
                (json!(notes), text)
            }
            (["search", text], None) => {
                let found = open()?.search(text)?;
                let lines = found.to_string();
                (json!(found), lines)
            }
            (["read", path], None) => {
                let note = open()?.read(path)?;
                (json!(note), note.content)
            }
            (["create", path], None) => saved(open()?.create(path, &stdin()?)?),
            (["append", path], None) => saved(open()?.append(path, &stdin()?)?),
            (["edit", path, old, new], None) => saved(open()?.edit(path, old, new)?),
            (["write", path], Some(hash)) => saved(open()?.write(path, &stdin()?, hash)?),
            _ => return Ok(None),
        }))
    }

    pub fn main() -> ExitCode {
        let args = match parse(std::env::args().skip(1)) {
            Ok(args) => args,
            Err(e) => {
                eprintln!("howlite-cli: {e}");
                return ExitCode::from(2);
            }
        };
        if args.words == ["help"] {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        if args.words == ["mcp"] {
            return match mcp::serve(io::stdin().lock(), io::stdout().lock(), args.vault) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            };
        }
        match run(&args) {
            Ok(Some((value, text))) => {
                let out = if args.json { format!("{value}\n") } else { text };
                // A closed pipe, as with `| head`, is not worth a panic.
                match io::stdout().write_all(out.as_bytes()) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(_) => ExitCode::FAILURE,
                }
            }
            Ok(None) => {
                eprint!("{HELP}");
                ExitCode::from(2)
            }
            Err(e) => {
                eprintln!("howlite-cli: {e}");
                ExitCode::from(if matches!(e, Failure::Changed) { 3 } else { 1 })
            }
        }
    }
}
