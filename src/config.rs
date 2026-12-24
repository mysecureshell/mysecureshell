// SPDX-License-Identifier: GPL-2.0-only
// Derived from the MySecureShell configuration format and policy semantics.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env, fmt,
    fs::{self, File},
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use chrono::{Local, NaiveDateTime, TimeZone};
use ipnet::IpNet;
use regex::bytes::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_DOCUMENT_BYTES: usize = 4 * MAX_FILE_BYTES;
const MAX_DEPTH: usize = 10;
const MAX_STATEMENTS: usize = 16_384;
const MAX_REGEX_BYTES: usize = 8192;
const MAX_REGEXES: usize = 512;
const DATE_FORMAT: &str = "%Y-%m-%d %H:%M:%S";

pub const LEGACY_CONFIG: &str = "/etc/ssh/sftp_config";
pub const FALLBACK_CONFIG: &str = "/etc/sshd/sftp_config";
pub const CONFIG_SELECTOR: &str = "/etc/mysecureshell/config-path";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Boolean,
    Count,
    Bytes,
    Seconds,
    Mode,
    TwoModes,
    Text,
    OptionalText,
    Profile,
    Deprecated,
}

macro_rules! options {
    ($($name:ident: $kind:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
        pub enum OptionName {
            $($name),+
        }

        impl OptionName {
            fn parse(name: &str) -> Result<Self> {
                match name {
                    $(stringify!($name) => Ok(Self::$name),)+
                    _ => bail!("unknown directive {name:?}"),
                }
            }

            fn kind(self) -> Kind {
                match self {
                    $(Self::$name => Kind::$kind),+
                }
            }
        }

        impl fmt::Display for OptionName {
            fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self {
                    $(Self::$name => out.write_str(stringify!($name)),)+
                }
            }
        }
    };
}

options! {
    GlobalDownload: Bytes, GlobalUpload: Bytes, Download: Bytes, Upload: Bytes,
    StayAtHome: Boolean, VirtualChroot: Boolean, LimitConnection: Count,
    LimitConnectionByUser: Count, LimitConnectionByIP: Count, Home: Text, Shell: Text,
    ResolveIP: Boolean, IdleTimeOut: Seconds, IgnoreHidden: Boolean,
    DirFakeUser: Boolean, DirFakeGroup: Boolean, DirFakeMode: Mode, HideNoAccess: Boolean,
    ByPassGlobalDownload: Boolean, ByPassGlobalUpload: Boolean, MaxOpenFilesForUser: Count,
    MaxReadFilesForUser: Count, MaxWriteFilesForUser: Count, ShowLinksAsLinks: Boolean,
    SftpProtocol: Count, LogFile: Text, LogLevel: Count, LogSyslog: Boolean,
    ConnectionMaxLife: Seconds, DisableAccount: Boolean, IsAdmin: Boolean,
    IsSimpleAdmin: Boolean, DisableRemoveDir: Boolean, DisableRemoveFile: Boolean,
    DisableReadFile: Boolean, DisableReadDir: Boolean, DisableWriteFile: Boolean,
    DisableSetAttribute: Boolean, DisableMakeDir: Boolean, DisableRename: Boolean,
    DisableSymLink: Boolean, DisableOverwrite: Boolean, DisableStatsFs: Boolean,
    Charset: Text, CanChangeRights: Boolean, CanChangeTime: Boolean, ExpireDate: OptionalText,
    ForceUser: Text, ForceGroup: Text, CreateHome: Boolean, DefaultRights: TwoModes,
    MinimumRights: TwoModes, MaximumRights: TwoModes, ForceRights: TwoModes, ApplyFileSpec: Text,
    CallbackUpload: Text, CallbackDownload: Text, CanRemoveDir: Deprecated,
    CanRemoveFile: Deprecated, GMTTime: Deprecated, HideFiles: Deprecated,
    PathAllowFilter: Deprecated, PathDenyFilter: Deprecated, Order: Profile,
    UseFullPath: Profile, Allow: Profile, Deny: Profile,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Section {
    Default,
    User,
    Group,
    IpRange,
    VirtualHost,
    FileSpec,
}

impl Section {
    fn parse(name: &str) -> Result<Self> {
        match name.to_ascii_lowercase().as_str() {
            "default" => Ok(Self::Default),
            "user" => Ok(Self::User),
            "group" => Ok(Self::Group),
            "iprange" => Ok(Self::IpRange),
            "virtualhost" => Ok(Self::VirtualHost),
            "filespec" => Ok(Self::FileSpec),
            _ => bail!("unknown section {name:?}"),
        }
    }

    fn validate(self, selector: Option<&str>) -> Result<()> {
        if self == Self::Default {
            ensure!(selector.is_none(), "Default does not accept a selector");
        } else {
            ensure!(
                selector.is_some_and(|value| !value.is_empty()),
                "{self:?} requires a selector"
            );
        }
        if self == Self::IpRange {
            parse_ip_range(selector.context("missing IP range")?)?;
        }
        if self == Self::VirtualHost {
            split_host(selector.context("missing virtual host")?)?;
        }
        Ok(())
    }

    fn matches(self, selector: Option<&str>, identity: &Identity) -> Result<bool> {
        let selector = selector.unwrap_or_default();
        match self {
            Self::Default => Ok(true),
            Self::User => Ok(selector == "*" || identity.user == selector),
            Self::Group => {
                Ok(selector == "*" || identity.groups.iter().any(|group| group == selector))
            }
            Self::IpRange => {
                let range = parse_ip_range(selector)?;
                Ok(identity.peer.is_some_and(|ip| range.contains(ip)))
            }
            Self::VirtualHost => {
                let Some(server) = identity.server else {
                    return Ok(false);
                };
                let (host, port) = split_host(selector)?;
                if port.is_some_and(|port| port != server.port()) {
                    return Ok(false);
                }
                if host == "*" {
                    return Ok(true);
                }
                if let Ok(ip) = host.parse::<IpAddr>() {
                    return Ok(ip == server.ip());
                }
                Ok((host, server.port())
                    .to_socket_addrs()
                    .with_context(|| format!("resolve VirtualHost {host:?}"))?
                    .any(|candidate| candidate.ip() == server.ip()))
            }
            Self::FileSpec => Ok(false),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, untagged)]
enum Statement {
    Rule {
        section: Section,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        rules: Vec<Statement>,
    },
    Option {
        option: OptionName,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
    },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    version: u8,
    rules: Vec<Statement>,
}

#[derive(Debug, Clone)]
pub struct Identity {
    pub user: String,
    pub groups: Vec<String>,
    pub home: PathBuf,
    pub peer: Option<IpAddr>,
    pub server: Option<SocketAddr>,
}

#[derive(Debug)]
enum Value {
    Flag(bool),
    Number(u64),
    Text(String),
    Modes { file: u32, directory: Option<u32> },
}

impl Value {
    fn parse(option: OptionName, args: &[String]) -> Result<Self> {
        let first = args.first().map_or("", String::as_str);
        match option.kind() {
            Kind::Boolean => {
                exactly(args, 1)?;
                Ok(Self::Flag(parse_bool(first)?))
            }
            Kind::Count => {
                exactly(args, 1)?;
                let count = first
                    .parse::<u32>()
                    .context("expected a nonnegative integer")?;
                if option == OptionName::SftpProtocol {
                    ensure!(
                        count == 0 || (3..=6).contains(&count),
                        "unsupported SFTP version"
                    );
                }
                Ok(Self::Number(u64::from(count)))
            }
            Kind::Bytes => Ok(Self::Number(quantity(args, true)?)),
            Kind::Seconds => Ok(Self::Number(quantity(args, false)?)),
            Kind::Mode => {
                exactly(args, 1)?;
                Ok(Self::Number(u64::from(mode(first)?)))
            }
            Kind::TwoModes => {
                ensure!((1..=2).contains(&args.len()), "expected one or two modes");
                let directory = args.get(1).map(|arg| mode(arg)).transpose()?;
                Ok(Self::Modes {
                    file: mode(first)?,
                    directory,
                })
            }
            Kind::Text => {
                exactly(args, 1)?;
                ensure!(!first.is_empty(), "expected a nonempty argument");
                if option == OptionName::Charset {
                    ensure!(
                        encoding_rs::Encoding::for_label(first.as_bytes()).is_some(),
                        "unsupported character encoding {first:?}"
                    );
                }
                Ok(Self::Text(first.to_string()))
            }
            Kind::OptionalText => {
                ensure!(args.len() <= 1, "expected at most one argument");
                if option == OptionName::ExpireDate && !first.is_empty() {
                    NaiveDateTime::parse_from_str(first, DATE_FORMAT)
                        .context("ExpireDate must use YYYY-MM-DD HH:MM:SS")?;
                }
                Ok(Self::Text(first.to_string()))
            }
            Kind::Deprecated => Ok(Self::Text(first.to_string())),
            Kind::Profile => bail!("directive belongs in a FileSpec section"),
        }
    }

    fn format(&self, kind: Kind) -> String {
        match self {
            Self::Number(value) if kind == Kind::Bytes => format!("{value} bytes/s"),
            Self::Number(value) if kind == Kind::Seconds => format!("{value}s"),
            Self::Number(value) => value.to_string(),
            Self::Flag(value) => value.to_string(),
            Self::Text(value) => value.clone(),
            Self::Modes {
                file,
                directory: Some(directory),
            } => format!("{file:04o} {directory:04o}"),
            Self::Modes {
                file,
                directory: None,
            } => format!("{file:04o}"),
        }
    }
}

#[derive(Debug)]
pub struct Policy {
    options: BTreeMap<OptionName, Value>,
    profiles: Vec<Profile>,
    pub home: PathBuf,
}

impl Policy {
    pub fn is_set(&self, option: OptionName) -> bool {
        self.options.contains_key(&option)
    }

    pub fn flag(&self, option: OptionName) -> bool {
        matches!(self.options.get(&option), Some(Value::Flag(true)))
    }

    pub fn number(&self, option: OptionName) -> u64 {
        match self.options.get(&option) {
            Some(Value::Number(value)) => *value,
            _ => 0,
        }
    }

    pub fn text(&self, option: OptionName) -> Option<&str> {
        match self.options.get(&option) {
            Some(Value::Text(value)) => Some(value),
            _ => None,
        }
    }

    pub fn mode(&self, option: OptionName, directory: bool) -> Option<u32> {
        match self.options.get(&option) {
            Some(Value::Modes {
                file,
                directory: dir,
            }) => {
                if directory {
                    *dir
                } else {
                    Some(*file)
                }
            }
            _ => None,
        }
    }

    pub fn expiry(&self) -> Result<Option<std::time::SystemTime>> {
        self.text(OptionName::ExpireDate)
            .filter(|value| !value.is_empty())
            .map(|value| {
                let timestamp = NaiveDateTime::parse_from_str(value, DATE_FORMAT)?;
                let timezone = Local
                    .from_local_datetime(&timestamp)
                    .earliest()
                    .context("ExpireDate is not a valid local time")?;
                Ok(timezone.into())
            })
            .transpose()
    }

    pub fn charset(&self) -> Option<&'static encoding_rs::Encoding> {
        self.text(OptionName::Charset)
            .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
    }

    pub fn permits_path(&self, absolute: &[u8], name: &[u8]) -> bool {
        self.profiles
            .iter()
            .all(|profile| profile.allows(if profile.full_path { absolute } else { name }))
    }

    pub fn print(&self, out: &mut impl Write) -> Result<()> {
        for (name, value) in &self.options {
            if name.kind() != Kind::Deprecated {
                writeln!(out, "{name} = {}", value.format(name.kind()))?;
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Profile {
    full_path: bool,
    allow_list: bool,
    patterns: Vec<Regex>,
}

impl Profile {
    fn compile(rules: &[Statement]) -> Result<Self> {
        let mut profile = Self {
            full_path: false,
            allow_list: false,
            patterns: Vec::new(),
        };
        for rule in rules {
            let Statement::Option { option, args } = rule else {
                bail!("a FileSpec cannot contain nested sections");
            };
            exactly(args, 1)?;
            let argument = args.first().context("missing argument")?;
            match option {
                OptionName::Order => match argument.as_str() {
                    "DenyAllow" => profile.allow_list = false,
                    "AllowDeny" => profile.allow_list = true,
                    _ => bail!("unknown FileSpec order {argument:?}"),
                },
                OptionName::UseFullPath => profile.full_path = parse_bool(argument)?,
                OptionName::Allow | OptionName::Deny => {
                    let expression = if argument == "all" { ".*" } else { argument };
                    ensure!(
                        expression.len() <= MAX_REGEX_BYTES,
                        "FileSpec expression is too large"
                    );
                    let pattern = RegexBuilder::new(expression)
                        .unicode(false)
                        .multi_line(true)
                        .size_limit(128 * 1024)
                        .build()
                        .with_context(|| format!("invalid FileSpec expression {expression:?}"))?;
                    if (*option == OptionName::Allow) == profile.allow_list && argument != "all" {
                        profile.patterns.push(pattern);
                    }
                }
                _ => bail!("{option} is not valid in a FileSpec"),
            }
        }
        Ok(profile)
    }

    fn allows(&self, path: &[u8]) -> bool {
        if self.patterns.is_empty() {
            return self.allow_list;
        }
        let matches = self
            .patterns
            .iter()
            .any(|expression| expression.is_match(path));
        self.allow_list == matches
    }
}

impl Document {
    /// Loads a legacy file or an explicitly selected `.yaml` / `.yml` document.
    pub fn read(path: &Path) -> Result<Self> {
        Self::read_with_trust(path, false)
    }

    /// Loads a policy for an authenticated account. Policy files and any
    /// resolved include directory must be under administrator ownership.
    pub fn read_session(path: &Path) -> Result<Self> {
        Self::read_with_trust(path, true)
    }

    fn read_with_trust(path: &Path, trusted: bool) -> Result<Self> {
        let version = 1;
        let document = if matches!(
            path.extension().and_then(|part| part.to_str()),
            Some("yaml" | "yml")
        ) {
            let data = read_limited(path, MAX_FILE_BYTES, trusted)?;
            serde_yaml_ng::from_slice::<Self>(&data)
                .with_context(|| format!("parse YAML configuration {}", path.display()))?
        } else {
            let mut reader = LegacyReader {
                trusted,
                ..LegacyReader::default()
            };
            let rules = reader.read(path, 0)?;
            Self { version, rules }
        };
        document
            .validate()
            .with_context(|| format!("validate {}", path.display()))?;
        Ok(document)
    }

    /// Converts the whole legacy policy, keeping order and unexpanded session variables.
    pub fn convert(source: &Path, destination: &Path) -> Result<()> {
        ensure!(
            !matches!(
                source.extension().and_then(|part| part.to_str()),
                Some("yaml" | "yml")
            ),
            "conversion requires a legacy source"
        );
        ensure!(
            matches!(
                destination.extension().and_then(|part| part.to_str()),
                Some("yaml" | "yml")
            ),
            "destination must end with .yaml or .yml"
        );
        let document = Self::read(source)?;
        let yaml = serde_yaml_ng::to_string(&document).context("serialize configuration")?;
        ensure!(
            yaml.len() <= MAX_FILE_BYTES,
            "converted YAML exceeds the size limit"
        );
        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut file = NamedTempFile::new_in(parent).context("create output file")?;
        file.write_all(yaml.as_bytes()).context("write output")?;
        file.as_file().sync_all().context("sync output")?;
        file.persist_noclobber(destination)
            .with_context(|| format!("create {}", destination.display()))?;
        Ok(())
    }

    pub fn evaluate(&self, identity: &Identity) -> Result<Policy> {
        let mut options = BTreeMap::from([
            (OptionName::CanChangeRights, Value::Flag(true)),
            (OptionName::CanChangeTime, Value::Flag(true)),
        ]);
        let mut profiles = HashMap::new();
        evaluate_rules(&self.rules, identity, &mut options, &mut profiles)?;
        let home = match options.get(&OptionName::Home) {
            Some(Value::Text(template)) => PathBuf::from(expand_home(template, identity)),
            _ => identity.home.clone(),
        };
        ensure!(home.is_absolute(), "session Home must be an absolute path");
        if options.contains_key(&OptionName::Home) {
            options.insert(
                OptionName::Home,
                Value::Text(home.to_string_lossy().into_owned()),
            );
        }
        let mut selected = Vec::new();
        if let Some(Value::Text(names)) = options.get(&OptionName::ApplyFileSpec) {
            let mut used = HashSet::new();
            for name in names.split(',').map(str::trim) {
                if used.insert(name) {
                    let profile = profiles
                        .remove(name)
                        .with_context(|| format!("unknown FileSpec {name:?}"))?;
                    selected.push(profile);
                }
            }
        }
        Ok(Policy {
            options,
            profiles: selected,
            home,
        })
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1,
            "unsupported YAML schema version {}",
            self.version
        );
        let mut total = 0;
        let mut regexes = 0;
        validate_rules(&self.rules, 0, &mut total, &mut regexes)
    }
}

/// Chooses the same file for the session, `--configtest`, and administrative commands.
/// Only a missing default legacy file permits using the alternate legacy path.
pub fn active_config(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path.to_owned());
    }
    let selector = Path::new(CONFIG_SELECTOR);
    match fs::symlink_metadata(selector) {
        Ok(meta) => {
            ensure!(meta.is_file(), "{CONFIG_SELECTOR} must be a regular file");
            let bytes = read_limited(selector, 4096, true)?;
            let text = std::str::from_utf8(&bytes).context("config-path must be UTF-8")?;
            let path = PathBuf::from(text.trim());
            ensure!(
                path.is_absolute() && !text.trim().contains(['\n', '\r', '\0']),
                "{CONFIG_SELECTOR} must contain one absolute path"
            );
            return Ok(path);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("inspect {CONFIG_SELECTOR}")),
    }
    let primary = Path::new(LEGACY_CONFIG);
    match fs::symlink_metadata(primary) {
        Ok(_) => Ok(primary.to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(PathBuf::from(FALLBACK_CONFIG))
        }
        Err(error) => Err(error).with_context(|| format!("inspect {LEGACY_CONFIG}")),
    }
}

fn evaluate_rules(
    rules: &[Statement],
    identity: &Identity,
    options: &mut BTreeMap<OptionName, Value>,
    profiles: &mut HashMap<String, Profile>,
) -> Result<()> {
    for statement in rules {
        match statement {
            Statement::Rule {
                section: Section::FileSpec,
                selector: Some(name),
                rules,
            } => {
                profiles.insert(name.clone(), Profile::compile(rules)?);
            }
            Statement::Rule {
                section,
                selector,
                rules,
            } => {
                if section.matches(selector.as_deref(), identity)? {
                    evaluate_rules(rules, identity, options, profiles)?;
                }
            }
            Statement::Option { option, args } => {
                let mut value = Value::parse(*option, args)?;
                if let Value::Modes { directory, .. } = &mut value
                    && directory.is_none()
                    && let Some(Value::Modes { directory: old, .. }) = options.get(option)
                {
                    *directory = *old;
                }
                options.insert(*option, value);
            }
        }
    }
    Ok(())
}

fn validate_rules(
    rules: &[Statement],
    depth: usize,
    total: &mut usize,
    regexes: &mut usize,
) -> Result<()> {
    ensure!(depth <= MAX_DEPTH, "configuration nesting is too deep");
    for statement in rules {
        *total += 1;
        ensure!(
            *total <= MAX_STATEMENTS,
            "configuration has too many statements"
        );
        match statement {
            Statement::Rule {
                section,
                selector,
                rules,
            } => {
                section.validate(selector.as_deref())?;
                if *section == Section::FileSpec {
                    *total += rules.len();
                    *regexes += rules
                        .iter()
                        .filter(|rule| {
                            matches!(
                                rule,
                                Statement::Option {
                                    option: OptionName::Allow | OptionName::Deny,
                                    ..
                                }
                            )
                        })
                        .count();
                    ensure!(
                        *regexes <= MAX_REGEXES,
                        "configuration has too many FileSpec patterns"
                    );
                    ensure!(
                        *total <= MAX_STATEMENTS,
                        "configuration has too many statements"
                    );
                    Profile::compile(rules)?;
                } else {
                    validate_rules(rules, depth + 1, total, regexes)?;
                }
            }
            Statement::Option { option, args } => {
                Value::parse(*option, args).with_context(|| option.to_string())?;
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct LegacyReader {
    active: HashSet<PathBuf>,
    bytes: usize,
    statements: usize,
    trusted: bool,
}

impl LegacyReader {
    fn read(&mut self, path: &Path, depth: usize) -> Result<Vec<Statement>> {
        ensure!(
            depth < MAX_DEPTH,
            "too many nested includes at {}",
            path.display()
        );
        let resolved = path
            .canonicalize()
            .with_context(|| format!("resolve {}", path.display()))?;
        ensure!(
            self.active.insert(resolved.clone()),
            "recursive include at {}",
            path.display()
        );
        let result = self.read_file(path, depth);
        self.active.remove(&resolved);
        result
    }

    fn read_file(&mut self, path: &Path, depth: usize) -> Result<Vec<Statement>> {
        let bytes = read_limited(path, MAX_FILE_BYTES, self.trusted)?;
        self.bytes += bytes.len();
        ensure!(
            self.bytes <= MAX_DOCUMENT_BYTES,
            "configuration includes exceed the total size limit"
        );
        let data = std::str::from_utf8(&bytes)
            .with_context(|| format!("{} must be UTF-8", path.display()))?;
        self.parse(&mut data.lines().enumerate(), path, None, depth)
    }

    fn parse<'a>(
        &mut self,
        lines: &mut impl Iterator<Item = (usize, &'a str)>,
        path: &Path,
        expected: Option<Section>,
        depth: usize,
    ) -> Result<Vec<Statement>> {
        ensure!(depth <= MAX_DEPTH, "configuration nesting is too deep");
        let mut rules = Vec::new();
        while let Some((index, line)) = lines.next() {
            let location = || format!("{}:{}", path.display(), index + 1);
            let line = without_comment(line).trim();
            if line.is_empty() {
                continue;
            }
            self.statements += 1;
            ensure!(
                self.statements <= MAX_STATEMENTS,
                "configuration has too many statements"
            );
            if let Some(tag) = line.strip_prefix('<') {
                let tag = tag.strip_suffix('>').with_context(location)?.trim();
                if let Some(close) = tag.strip_prefix('/') {
                    let section = Section::parse(close.trim()).with_context(location)?;
                    ensure!(
                        Some(section) == expected,
                        "{}: unexpected closing tag {close:?}",
                        location()
                    );
                    return Ok(rules);
                }
                let mut parts = tag.splitn(2, char::is_whitespace);
                let name = parts.next().context("section name expected")?;
                let section = Section::parse(name).with_context(location)?;
                let selector = parts.next().map(str::trim).filter(|part| !part.is_empty());
                section.validate(selector).with_context(location)?;
                let children = self.parse(lines, path, Some(section), depth + 1)?;
                rules.push(Statement::Rule {
                    section,
                    selector: selector.map(str::to_owned),
                    rules: children,
                });
                continue;
            }
            let mut words = words(line).with_context(location)?.into_iter();
            let Some(name) = words.next() else { continue };
            let args: Vec<_> = words.collect();
            if name == "Include" && expected != Some(Section::FileSpec) {
                exactly(&args, 1).with_context(location)?;
                let include = args.first().context("include path expected")?;
                rules.extend(
                    self.read(Path::new(include), depth + 1)
                        .with_context(location)?,
                );
            } else {
                let option = OptionName::parse(&name).with_context(location)?;
                if expected != Some(Section::FileSpec) {
                    Value::parse(option, &args).with_context(location)?;
                }
                rules.push(Statement::Option { option, args });
            }
        }
        ensure!(
            expected.is_none(),
            "{}: unclosed section {expected:?}",
            path.display()
        );
        Ok(rules)
    }
}

fn read_limited(path: &Path, limit: usize, trusted: bool) -> Result<Vec<u8>> {
    use std::os::unix::fs::MetadataExt;

    use rustix::fs::{FileType, Mode, OFlags, fstat, open};
    let canonical;
    let path = if trusted {
        canonical = path
            .canonicalize()
            .with_context(|| format!("resolve {}", path.display()))?;
        for directory in canonical.ancestors().skip(1) {
            let metadata = fs::symlink_metadata(directory)?;
            ensure!(
                metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
                "{} must be a directory writable only by root",
                directory.display()
            );
        }
        canonical.as_path()
    } else {
        path
    };
    let fd = open(
        path,
        OFlags::RDONLY
            | OFlags::CLOEXEC
            | OFlags::NONBLOCK
            | if trusted {
                OFlags::NOFOLLOW
            } else {
                OFlags::empty()
            },
        Mode::empty(),
    )
    .with_context(|| format!("open {}", path.display()))?;
    let status = fstat(&fd).with_context(|| format!("stat {}", path.display()))?;
    ensure!(
        FileType::from_raw_mode(status.st_mode) == FileType::RegularFile,
        "{} must be a regular file",
        path.display()
    );
    if trusted {
        ensure!(
            status.st_uid == 0 && status.st_mode & 0o022 == 0,
            "{} must be a configuration file writable only by root",
            path.display()
        );
    }
    let mut bytes = Vec::new();
    File::from(fd)
        .take(u64::try_from(limit)? + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= limit,
        "{} exceeds the size limit",
        path.display()
    );
    Ok(bytes)
}

fn without_comment(line: &str) -> &str {
    let mut quotes = None;
    let mut escaped = false;
    for (index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quotes, ch) {
            (None, '\\') => escaped = true,
            (None, '\'' | '"') => quotes = Some(ch),
            (Some(quote), current) if quote == current => quotes = None,
            (None, '#') => return line.get(..index).unwrap_or(line),
            _ => {}
        }
    }
    line
}

fn words(line: &str) -> Result<Vec<String>> {
    let mut result = Vec::new();
    let mut word = String::new();
    let mut quotes = None;
    let mut started = false;
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        match (quotes, ch) {
            (None, '\'' | '"') => {
                quotes = Some(ch);
                started = true;
            }
            (Some(quote), current) if quote == current => quotes = None,
            (None, '\\') => {
                word.push(chars.next().context("unfinished escape")?);
                started = true;
            }
            (None, current) if current.is_whitespace() => {
                if started {
                    if word != "=" {
                        result.push(std::mem::take(&mut word));
                    } else {
                        word.clear();
                    }
                    started = false;
                }
            }
            _ => {
                word.push(ch);
                started = true;
            }
        }
    }
    ensure!(quotes.is_none(), "unfinished quote");
    if started && word != "=" {
        result.push(word);
    }
    Ok(result)
}

fn exactly(args: &[String], count: usize) -> Result<()> {
    ensure!(args.len() == count, "expected {count} argument(s)");
    Ok(())
}

fn parse_bool(text: &str) -> Result<bool> {
    match text.to_ascii_lowercase().as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => bail!("invalid boolean {text:?}"),
    }
}

fn mode(text: &str) -> Result<u32> {
    let mode = u32::from_str_radix(text, 8).context("expected an octal mode")?;
    ensure!(mode <= 0o7777, "octal mode is out of range");
    Ok(mode)
}

fn quantity(args: &[String], bytes: bool) -> Result<u64> {
    ensure!(
        (1..=2).contains(&args.len()),
        "expected a quantity and optional unit"
    );
    let text = args.concat();
    let split = text
        .find(|ch: char| !ch.is_ascii_digit() && ch != '.')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let factor = match (bytes, unit.to_ascii_lowercase().as_str()) {
        (true, "" | "b" | "b/s" | "o" | "o/s" | "bytes/s") | (false, "" | "s") => 1,
        (true, "k" | "kb" | "ko" | "k/s" | "ko/s" | "kb/s" | "kib/s") => 1024,
        (true, "m" | "mb" | "mo" | "m/s" | "mo/s" | "mb/s" | "mib/s") => 1024 * 1024,
        (false, "m") => 60,
        (false, "h") => 3600,
        (false, "d") => 86400,
        _ => bail!("invalid unit {unit:?}"),
    };
    if let Some((integer, fraction)) = number.split_once('.') {
        ensure!(
            bytes && !fraction.is_empty() && fraction.len() <= 9,
            "invalid fractional quantity"
        );
        let integer = integer.parse::<u64>()?;
        let digits = u32::try_from(fraction.len())?;
        let fraction = fraction.parse::<u64>()? * factor / 10_u64.pow(digits);
        integer
            .checked_mul(factor)
            .and_then(|result| result.checked_add(fraction))
            .context("quantity is too large")
    } else {
        number
            .parse::<u64>()?
            .checked_mul(factor)
            .context("quantity is too large")
    }
}

fn expand_home(template: &str, identity: &Identity) -> String {
    let expression = Regex::new(r"\$\{([A-Za-z0-9_]+)\}|\$([A-Za-z0-9_]+)");
    let Ok(expression) = expression else {
        return template.to_owned();
    };
    let result = expression.replace_all(
        template.as_bytes(),
        |captures: &regex::bytes::Captures<'_>| {
            let Some(variable) = captures.get(1).or_else(|| captures.get(2)) else {
                return Vec::new();
            };
            match std::str::from_utf8(variable.as_bytes()) {
                Ok("USER" | "LOGNAME") => identity.user.as_bytes().to_vec(),
                Ok("HOME") => identity.home.as_os_str().as_encoded_bytes().to_vec(),
                Ok("SSH_IP") => identity
                    .peer
                    .map_or_else(Vec::new, |ip| ip.to_string().into_bytes()),
                Ok(name) => env::var(name).map_or_else(
                    |_| {
                        captures
                            .get(0)
                            .map_or_else(Vec::new, |value| value.as_bytes().to_vec())
                    },
                    String::into_bytes,
                ),
                Err(_) => Vec::new(),
            }
        },
    );
    String::from_utf8_lossy(&result).into_owned()
}

fn split_host(selector: &str) -> Result<(&str, Option<u16>)> {
    if let Some(host) = selector.strip_prefix('[') {
        let (host, tail) = host.split_once(']').context("invalid bracketed host")?;
        host.parse::<IpAddr>()?;
        return match tail.strip_prefix(':') {
            Some(port) => Ok((host, Some(port.parse()?))),
            None if tail.is_empty() => Ok((host, None)),
            None => bail!("invalid bracketed host suffix"),
        };
    }
    if selector.parse::<IpAddr>().is_ok() {
        return Ok((selector, None));
    }
    if let Some((host, port)) = selector.rsplit_once(':') {
        ensure!(!host.is_empty(), "empty virtual host");
        Ok((host, Some(port.parse()?)))
    } else {
        Ok((selector, None))
    }
}

enum IpRange {
    Network(IpNet),
    Span(Ipv4Addr, Ipv4Addr),
}

impl IpRange {
    fn contains(&self, ip: IpAddr) -> bool {
        match (self, ip) {
            (Self::Network(network), ip) => network.contains(&ip),
            (Self::Span(start, end), IpAddr::V4(ip)) => (*start..=*end).contains(&ip),
            (Self::Span(_, _), IpAddr::V6(_)) => false,
        }
    }
}

fn parse_ip_range(text: &str) -> Result<IpRange> {
    if let Some((start, end)) = text.split_once('-') {
        let start = start.parse::<Ipv4Addr>()?;
        let end = if end.contains('.') {
            end.parse::<Ipv4Addr>()?
        } else {
            let [a, b, c, _] = start.octets();
            Ipv4Addr::new(a, b, c, end.parse()?)
        };
        ensure!(start <= end, "reversed IPv4 range");
        Ok(IpRange::Span(start, end))
    } else if let Ok(ip) = text.parse::<IpAddr>() {
        Ok(IpRange::Network(IpNet::from(ip)))
    } else {
        Ok(IpRange::Network(text.parse()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn identity() -> Identity {
        Identity {
            user: "casey".into(),
            groups: vec!["transfer".into()],
            home: "/home/casey".into(),
            peer: Some("192.0.2.10".parse().unwrap()),
            server: Some("192.0.2.1:22".parse().unwrap()),
        }
    }

    #[test]
    fn legacy_conversion_preserves_order_scopes_and_directory_modes() {
        let fixture = tempdir().unwrap();
        let source = fixture.path().join("sftp_config");
        let fragment = fixture.path().join("accounts.conf");
        let target = fixture.path().join("sftp_config.yaml");
        fs::write(
            &fragment,
            "<User casey>\n DefaultRights 0600\n Home /srv/${USER}\n</User>\n",
        )
        .unwrap();
        fs::write(&source, format!(
            "<Default>\n DefaultRights 0640 0750\n</Default>\nInclude \"{}\"\n<Group transfer>\n DisableWriteFile true\n</Group>\n",
            fragment.display()
        )).unwrap();
        Document::convert(&source, &target).unwrap();
        let yaml = fs::read_to_string(&target).unwrap();
        assert!(yaml.contains("${USER}"));
        for configuration in [&source, &target] {
            let policy = Document::read(configuration)
                .unwrap()
                .evaluate(&identity())
                .unwrap();
            assert_eq!(policy.home, Path::new("/srv/casey"));
            assert!(policy.flag(OptionName::DisableWriteFile));
            assert_eq!(policy.mode(OptionName::DefaultRights, false), Some(0o600));
            assert_eq!(policy.mode(OptionName::DefaultRights, true), Some(0o750));
        }
        assert!(Document::convert(&source, &target).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), yaml);
    }

    #[test]
    fn yaml_rejects_duplicate_and_unknown_keys() {
        let fixture = tempdir().unwrap();
        let path = fixture.path().join("sftp.yaml");
        for document in [
            "version: 1\nversion: 1\nrules: []",
            "version: 1\nrules: []\nextra: false",
            "version: 1\nrules: [{option: DisableWriteFile, args: ['true'], extra: false}]",
            "version: 1\nrules: [{option: DisableWriteFile, args: ['maybe']}]",
        ] {
            fs::write(&path, document).unwrap();
            assert!(Document::read(&path).is_err(), "{document}");
        }
    }

    #[test]
    fn invalid_include_never_publishes_output() {
        let fixture = tempdir().unwrap();
        let source = fixture.path().join("sftp_config");
        let target = fixture.path().join("sftp_config.yaml");
        fs::write(&source, format!("Include {}\n", source.display())).unwrap();
        assert!(Document::convert(&source, &target).is_err());
        assert!(!target.exists());
    }
}
