//! Method declarations travel with the clap command that owns them.
use clap::{Command, builder::CommandExt};
use truenas_core::MethodClass;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Methods {
    Area(&'static [(&'static str, &'static str)]),
    Fixed(&'static str),
    Session,
}

impl CommandExt for Methods {}

pub(crate) fn tag(command: Command) -> Command {
    match command.get::<Methods>().copied() {
        Some(Methods::Area(entries)) => command.mut_subcommands(|leaf| {
            if let Some(&(_, method)) = entries.iter().find(|(name, _)| *name == leaf.get_name()) {
                tag(leaf.add(Methods::Fixed(method)))
            } else {
                leaf
            }
        }),
        Some(Methods::Fixed(method)) => {
            let class = MethodClass::of(method);
            if matches!(class, MethodClass::Write | MethodClass::Destructive)
                && let Some(about) = command.get_about()
            {
                let tagged = format!("{about} ({class})");
                return command.about(tagged);
            }
            command
        }
        Some(Methods::Session) | None => command,
    }
}
