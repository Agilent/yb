use async_trait::async_trait;
use std::ffi::OsString;
use std::process::Command;

use console::Style;
use eyre::Context;
use indicatif::MultiProgress;

use crate::Config;
use crate::commands::SubcommandRunner;
use crate::core::tool_context::require_tool_context;
use crate::errors::YbResult;
use crate::util::paths::make_relative_to_cwd;

/// Run a command on each top-level layer repository. Works like 'mr run'.
#[derive(Debug, clap::Parser)]
pub struct RunCommand {
    /// Command and arguments to run on all top-level layer repositories
    #[arg(trailing_var_arg = true)]
    args: Vec<OsString>,

    /// Don't print return codes
    #[arg(short = 'n', long = "no-return-codes")]
    flag_no_return_codes: bool,
}

#[async_trait]
impl SubcommandRunner for RunCommand {
    async fn run(&self, config: &mut Config, _mp: &MultiProgress) -> YbResult<()> {
        let context = require_tool_context(config)?;
        let repos = context
            .sources_repos()
            .context("can't enumerate layer repos - was the Yocto environment activated?")?;
        if self.args.is_empty() {
            return Err(eyre::eyre!("must pass a command"));
        }

        for repo in &repos {
            let dname_path = repo.workdir().unwrap();
            let dname = dname_path
                .file_name()
                .ok_or_else(|| eyre::eyre!("workdir has no path name?"))?;

            let header = Style::from_dotted_str("blue.bold").apply_to(dname.to_str().unwrap());

            println!(
                "\n{} [{}]:",
                header,
                make_relative_to_cwd(dname_path)?.display()
            );

            let result = Command::new(&self.args[0])
                .args(&self.args[1..])
                .current_dir(repo.workdir().unwrap())
                .spawn()?
                .wait()?;

            if !self.flag_no_return_codes {
                let (color, return_code_text) = match result.code() {
                    Some(0) => (Style::from_dotted_str("green"), String::from("0")),
                    Some(code) => (Style::from_dotted_str("red"), code.to_string()),
                    None => (
                        Style::from_dotted_str("yellow"),
                        String::from("[terminated by signal]"),
                    ),
                };

                println!(
                    "{}: {}",
                    color.bold().apply_to("return code"),
                    return_code_text
                );
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::Subcommands;
    use crate::yb_options::YbOptions;
    use clap::Parser;

    #[test]
    fn forwards_options_after_the_command() {
        let options =
            YbOptions::try_parse_from(["yb", "run", "-n", "git", "--help", "--color", "always"])
                .unwrap();
        let Subcommands::Run(command) = options.command else {
            panic!("expected the run subcommand");
        };

        assert!(command.flag_no_return_codes);
        assert_eq!(
            command.args,
            ["git", "--help", "--color", "always"].map(OsString::from)
        );
        assert!(options.color.is_none());
    }
}
