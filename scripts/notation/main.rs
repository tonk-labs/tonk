use dialog_notation::{Analyzer, compiler::check};
use std::{env, fs, process::ExitCode};

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let analyzer = Analyzer::new()?.with_policies(dialog_html::policies());
    let mut failed = false;
    for path in env::args().skip(1) {
        let data = fs::read_to_string(&path)?;
        let (name, rest) = data.split_once('\n').ok_or("missing source")?;
        let (expected, source) = rest.split_once('\n').ok_or("missing expectation")?;
        let checked = check(&analyzer, source);
        let errors: Vec<_> = checked.refusals().collect();
        let ok = if expected.is_empty() {
            errors.is_empty() && (!checked.steps().is_empty() || !checked.declarations().is_empty())
        } else {
            errors.len() == 1 && errors[0].message.contains(expected)
        };
        if !ok {
            failed = true;
            eprintln!(
                "{name}: expected {expected:?}, got {} step(s)",
                checked.steps().len()
            );
            for error in errors {
                eprintln!("  {:?}: {}", error.span, error.message);
            }
        }
    }
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}
