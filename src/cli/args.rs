use crate::channel::Span;
use crate::encoder::PackOptions;
use crate::window::LaneSelection;
use crate::{Error, Result};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::str::FromStr;

pub(super) struct Arguments {
    command: String,
    positional: Vec<OsString>,
    options: BTreeMap<String, Option<OsString>>,
}

impl Arguments {
    pub(super) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self> {
        let mut args = args.into_iter();
        let command = args
            .next()
            .unwrap_or_else(|| OsString::from("help"))
            .into_string()
            .map_err(|_| Error::Usage("command must be valid UTF-8".into()))?;
        let mut positional = Vec::new();
        let mut options = BTreeMap::new();
        let mut literal = false;

        while let Some(arg) = args.next() {
            if literal {
                positional.push(arg);
                continue;
            }
            if arg == "--" {
                literal = true;
                continue;
            }
            let Some(option) = arg.to_str().and_then(|arg| arg.strip_prefix("--")) else {
                positional.push(arg);
                continue;
            };

            let value = match option {
                "replace" => None,
                "lanes" | "block" | "prefix" | "minimum" | "from" | "limit" | "flush-every"
                | "outside" | "outside-limit" | "outside-ticks" | "max-outside" | "extend"
                | "extension" | "extra" | "extra-ticks" | "lookahead" | "look-beyond"
                | "ahead" | "forward" | "beyond" | "search" | "search-limit" | "verify"
                | "verify-limit" | "verify-ticks" | "check" | "check-ticks" | "budget"
                | "reach" => Some(
                    args.next().ok_or_else(|| Error::Usage(format!("--{option} requires a value")))?,
                ),
                _ => return Err(Error::Usage(format!("unknown option --{option}"))),
            };
            if options.insert(option.to_owned(), value).is_some() {
                return Err(Error::Usage(format!("option --{option} repeated")));
            }
        }

        Ok(Self { command, positional, options })
    }

    pub(super) fn command(&self) -> &str {
        &self.command
    }

    pub(super) fn expect(&self, count: usize, allowed: &[&str]) -> Result<()> {
        if self.positional.len() != count {
            return Err(Error::Usage(format!(
                "{} expects {count} arguments; use --help", self.command
            )));
        }
        if let Some(option) = self.options.keys().find(|name| !allowed.contains(&name.as_str())) {
            return Err(Error::Usage(format!("{} does not accept --{option}", self.command)));
        }
        Ok(())
    }

    pub(super) fn path(&self, index: usize) -> &Path {
        Path::new(&self.positional[index])
    }

    pub(super) fn text(&self, index: usize, label: &str) -> Result<&str> {
        self.positional[index]
            .to_str()
            .ok_or_else(|| Error::Usage(format!("{label} must be UTF-8")))
    }

    pub(super) fn number<T: FromStr>(&self, index: usize, label: &str) -> Result<T> {
        self.text(index, label)?
            .parse()
            .map_err(|_| Error::Usage(format!("{label} must be a valid integer")))
    }

    pub(super) fn span(&self, index: usize) -> Result<Span> {
        let start = self.number(index, "start")?;
        let end = self.number(index + 1, "end")?;
        Span::new(start, end)
    }

    pub(super) fn flag(&self, name: &str) -> bool {
        self.options.contains_key(name)
    }

    fn option(&self, name: &str) -> Result<Option<&str>> {
        self.options
            .get(name)
            .and_then(Option::as_ref)
            .map(|value| {
                value.to_str().ok_or_else(|| Error::Usage(format!("--{name} must be UTF-8")))
            })
            .transpose()
    }

    pub(super) fn option_number<T: FromStr>(&self, name: &str) -> Result<Option<T>> {
        self.option(name)?
            .map(|value| {
                value.parse().map_err(|_| Error::Usage(format!("--{name} must be a valid integer")))
            })
            .transpose()
    }

    pub(super) fn lane_selection(&self) -> Result<LaneSelection> {
        match self.option("lanes")? {
            Some(value) => {
                let names = value.split(',').map(str::to_owned).collect();
                Ok(LaneSelection::Names(names))
            }
            None => Ok(LaneSelection::All),
        }
    }

    pub(super) fn block_ticks(&self, backup: Option<u64>) -> Result<u64> {
        Ok(self.option_number("block")?.or(backup).unwrap_or(PackOptions::default().block_ticks))
    }
}
