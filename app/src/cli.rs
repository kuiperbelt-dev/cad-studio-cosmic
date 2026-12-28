//! The command line. It takes no files: an argument that is not an option is
//! ignored and the app starts.

/// What the arguments ask for.
#[derive(Debug, PartialEq, Eq)]
pub enum Invocation {
    Launch,
    Help,
    Version,
    UnknownOption(String),
}

/// The `--help` text.
pub const HELP: &str = "\
Usage: cad-studio [OPTION]

Describe a part and get a printable model.

Options:
  -h, --help     Show this help and exit
  -V, --version  Print the version and exit
";

/// Reads the arguments after the program name. The first option decides;
/// `--` ends the options.
pub fn parse<I: IntoIterator<Item = std::ffi::OsString>>(args: I) -> Invocation {
    for arg in args {
        match arg.to_string_lossy().as_ref() {
            "-h" | "--help" => return Invocation::Help,
            "-V" | "--version" => return Invocation::Version,
            "--" => break,
            text if text.len() > 1 && text.starts_with('-') => {
                return Invocation::UnknownOption(text.to_string());
            }
            _ => {}
        }
    }
    Invocation::Launch
}

#[cfg(test)]
mod tests {}
