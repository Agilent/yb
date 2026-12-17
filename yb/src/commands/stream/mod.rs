use enum_dispatch::enum_dispatch;

pub use add::StreamAddCommand;
pub use list::StreamListCommand;
pub use set_url::StreamSetUrlCommand;
pub use update::StreamUpdateCommand;

mod add;
mod list;
mod set_url;
mod update;

#[enum_dispatch(SubcommandRunner)]
#[derive(Debug, clap::Subcommand)]
pub enum StreamSubcommands {
    Add(StreamAddCommand),
    List(StreamListCommand),
    SetUrl(StreamSetUrlCommand),
    Update(StreamUpdateCommand),
}
