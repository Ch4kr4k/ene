//! The `ene` binary: it reads the command line (`cli_args.rs`). Everything
//! else is in the `ene-tui` library.

mod cli_args;
#[cfg(test)]
mod test_lock;
#[cfg(test)]
mod tests;

fn main() {
    ene_tui::cli_main(cli_args::parse_args);
}
