// SPDX-License-Identifier: GPL-2.0-only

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
    let defaults = Document::read(&source)
        .unwrap()
        .evaluate(&Identity {
            user: "another".into(),
            ..identity()
        })
        .unwrap();
    let mut printed = Vec::new();
    defaults.print(&mut printed).unwrap();
    assert!(
        String::from_utf8(printed)
            .unwrap()
            .contains("DefaultRights = 0640 0750")
    );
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
        "version: 1\nrules: [{option: DisableWriteFile, args: ['true'], value: false}]",
        "version: 1\nrules: [{section: file_spec, selector: uploads, rules: [], profile: {}}]",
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

fn legacy(source: &str) -> Result<Document> {
    let directory = tempdir()?;
    let path = directory.path().join("sftp_config");
    fs::write(&path, source)?;
    Document::read(&path)
}

#[test]
fn selectors_use_peer_server_port_and_declared_order() {
    let document = legacy(
        r#"
<Default>
    Download 1k
</Default>
<IpRange 192.0.2.1-20>
    Download 2k
</IpRange>
<IpRange 192.0.2.1-192.0.2.20>
    Upload 3k
</IpRange>
<IpRange 2001:db8::/32>
    Download 4k
</IpRange>
<VirtualHost *:22>
    MaxOpenFilesForUser 5
</VirtualHost>
<VirtualHost 192.0.2.1:22>
    MaxReadFilesForUser 6
</VirtualHost>
<VirtualHost [2001:db8::1]:2200>
    MaxReadFilesForUser 7
</VirtualHost>
"#,
    )
    .unwrap();
    let mut account = identity();
    let policy = document.evaluate(&account).unwrap();
    assert_eq!(policy.number(OptionName::Download), 2048);
    assert_eq!(policy.number(OptionName::Upload), 3072);
    assert_eq!(policy.number(OptionName::MaxOpenFilesForUser), 5);
    assert_eq!(policy.number(OptionName::MaxReadFilesForUser), 6);
    account.peer = Some("2001:db8::32".parse().unwrap());
    account.server = Some("[2001:db8::1]:2200".parse().unwrap());
    let policy = document.evaluate(&account).unwrap();
    assert_eq!(policy.number(OptionName::Download), 4096);
    assert_eq!(policy.number(OptionName::Upload), 0);
    assert_eq!(policy.number(OptionName::MaxOpenFilesForUser), 0);
    assert_eq!(policy.number(OptionName::MaxReadFilesForUser), 7);
    account.server = None;
    assert!(
        !document
            .evaluate(&account)
            .unwrap()
            .is_set(OptionName::MaxReadFilesForUser)
    );
}

#[test]
fn virtual_host_matches_resolved_local_address() {
    let document =
        legacy("<VirtualHost localhost:22>\nDisableAccount true\n</VirtualHost>").unwrap();
    let mut account = identity();
    account.server = Some("127.0.0.1:22".parse().unwrap());
    assert!(
        document
            .evaluate(&account)
            .unwrap()
            .flag(OptionName::DisableAccount)
    );
    account.server = Some("192.0.2.1:22".parse().unwrap());
    assert!(
        !document
            .evaluate(&account)
            .unwrap()
            .flag(OptionName::DisableAccount)
    );
}

#[test]
fn address_only_virtual_host_applies_on_each_local_port() {
    let document = legacy("<VirtualHost 127.0.0.1>\nDisableAccount true\n</VirtualHost>").unwrap();
    let mut account = identity();
    for (address, should_match) in [
        ("127.0.0.1:22", true),
        ("127.0.0.1:2222", true),
        ("127.0.0.2:22", false),
    ] {
        account.server = Some(address.parse().unwrap());
        assert_eq!(
            document
                .evaluate(&account)
                .unwrap()
                .flag(OptionName::DisableAccount),
            should_match,
            "{address}"
        );
    }
}

#[test]
fn ip_range_and_virtual_host_reject_invalid_selectors() {
    assert!(
        parse_ip_range("192.0.2.1")
            .unwrap()
            .contains("192.0.2.1".parse().unwrap())
    );
    assert!(parse_ip_range("192.0.2.5-2").is_err());
    assert!(parse_ip_range("192.0.2.0/33").is_err());
    assert_eq!(split_host("[::1]").unwrap(), ("::1", None));
    assert_eq!(split_host("192.0.2.1").unwrap(), ("192.0.2.1", None));
    for host in [
        "[::1",
        "[::1]suffix",
        "[not an IP]:22",
        ":22",
        "localhost:65536",
    ] {
        assert!(split_host(host).is_err(), "{host}");
    }
}

#[test]
fn filespec_combines_path_allow_list_and_filename_deny_list() {
    let document = legacy(
        r#"
<FileSpec path>
    Order AllowDeny
    UseFullPath true
    Allow '^/srv/shared/'
</FileSpec>
<FileSpec name>
    Order DenyAllow
    Deny '\.tmp$'
</FileSpec>
ApplyFileSpec path,name,path
"#,
    )
    .unwrap();
    let policy = document.evaluate(&identity()).unwrap();
    assert!(policy.permits_path(b"/srv/shared/text.txt", b"text.txt"));
    assert!(!policy.permits_path(b"/home/casey/text.txt", b"text.txt"));
    assert!(!policy.permits_path(b"/srv/shared/edit.tmp", b"edit.tmp"));

    let empty = legacy("<FileSpec empty>\nDeny all\n</FileSpec>\nApplyFileSpec empty").unwrap();
    assert!(
        !empty
            .evaluate(&identity())
            .unwrap()
            .permits_path(b"/text", b"text")
    );
    let unknown = legacy("ApplyFileSpec missing").unwrap();
    assert!(
        unknown
            .evaluate(&identity())
            .unwrap_err()
            .to_string()
            .contains("unknown FileSpec")
    );
}

#[test]
fn prepared_profiles_keep_scope_order_and_share_the_compiled_profile() {
    let fixture = tempdir().unwrap();
    let source = fixture.path().join("sftp_config");
    let yaml = fixture.path().join("sftp_config.yaml");
    fs::write(
        &source,
        "<FileSpec uploads>\nOrder DenyAllow\nDeny '^global'\n</FileSpec>\n\
         ApplyFileSpec uploads\nDefaultRights 0640 0750\n\
         <User casey>\n<FileSpec uploads>\nOrder DenyAllow\nDeny '^personal'\n\
         </FileSpec>\nDefaultRights 0600\n</User>\n",
    )
    .unwrap();
    Document::convert(&source, &yaml).unwrap();
    let serialized = fs::read_to_string(&yaml).unwrap();
    assert!(!serialized.contains("profile:"));
    assert!(!serialized.contains("value:"));

    let account = identity();
    let other = Identity {
        user: "other".into(),
        ..account.clone()
    };
    for path in [&source, &yaml] {
        let document = Document::read(path).unwrap();
        let scoped = document.evaluate(&account).unwrap();
        let defaults = document.evaluate(&other).unwrap();
        assert!(scoped.permits_path(b"/global.txt", b"global.txt"));
        assert!(!scoped.permits_path(b"/personal.txt", b"personal.txt"));
        assert!(!defaults.permits_path(b"/global.txt", b"global.txt"));
        assert!(defaults.permits_path(b"/personal.txt", b"personal.txt"));
        assert_eq!(scoped.mode(OptionName::DefaultRights, false), Some(0o600));
        assert_eq!(scoped.mode(OptionName::DefaultRights, true), Some(0o750));
        let repeated = document.evaluate(&account).unwrap();
        assert!(Arc::ptr_eq(&scoped.profiles[0], &repeated.profiles[0]));
    }

    let raw: Document = serde_yaml_ng::from_str(&serialized).unwrap();
    let scoped = raw.evaluate(&account).unwrap();
    assert!(!scoped.permits_path(b"/personal.txt", b"personal.txt"));
    assert_eq!(scoped.mode(OptionName::DefaultRights, true), Some(0o750));
}

#[test]
fn loading_validates_profiles_even_in_inactive_account_sections() {
    let error =
        legacy("<User other>\n<FileSpec uploads>\nDeny '['\n</FileSpec>\n</User>").unwrap_err();
    assert!(format!("{error:#}").contains("invalid FileSpec expression"));
}

#[test]
fn malformed_legacy_directives_and_sections_are_rejected() {
    for (source, reason) in [
        (
            "<Default extra>\n</Default>",
            "Default does not accept a selector",
        ),
        ("<User>\n</User>", "requires a selector"),
        ("<Mystery>\n</Mystery>", "unknown section"),
        ("<Group test>\n</User>", "unexpected closing tag"),
        ("<Default>\n", "unclosed section"),
        ("<Default\n", "config"),
        ("UnknownOption 1\n", "unknown directive"),
        ("DisableReadFile yes\n", "invalid boolean"),
        ("LimitConnection -1\n", "nonnegative integer"),
        ("SftpProtocol 2\n", "unsupported SFTP version"),
        ("SftpProtocol 3 4\n", "expected 1 argument"),
        ("DefaultRights 0755 0644 0444\n", "one or two modes"),
        ("DirFakeMode 999\n", "octal"),
        ("DirFakeMode 10000\n", "out of range"),
        ("Home ''\n", "nonempty"),
        ("Home '/unfinished\n", "unfinished quote"),
        ("Home /unfinished\\\n", "unfinished escape"),
        (
            "Charset unloaded-default\n",
            "unsupported character encoding",
        ),
        ("ExpireDate someday\n", "ExpireDate"),
        ("Order DenyAllow\n", "belongs in a FileSpec"),
        (
            "<FileSpec example>\nOrder random\n</FileSpec>",
            "unknown FileSpec order",
        ),
        (
            "<FileSpec example>\nDeny '['\n</FileSpec>",
            "invalid FileSpec expression",
        ),
        (
            "<FileSpec example>\nHome /tmp\n</FileSpec>",
            "not valid in a FileSpec",
        ),
        (
            "<FileSpec example>\n<Default>\n</Default>\n</FileSpec>",
            "nested sections",
        ),
    ] {
        let error = legacy(source).unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{source}: {error:#}");
    }
}

#[test]
fn numeric_quantities_use_checked_units() {
    let args = |input: &str| {
        input
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    for (input, bytes, expected) in [
        ("1.5 k/s", true, 1536),
        ("2 MiB/s", true, 2_097_152),
        ("12 o", true, 12),
        ("5", false, 5),
        ("2h", false, 7200),
        ("2d", false, 172_800),
    ] {
        assert_eq!(quantity(&args(input), bytes).unwrap(), expected);
    }
    for (input, bytes) in [
        ("", true),
        ("2 m s", false),
        ("1.5m", false),
        ("5µ", true),
        ("18446744073709551615k", true),
        ("0.0000000001k", true),
    ] {
        assert!(quantity(&args(input), bytes).is_err(), "{input}");
    }
}

#[test]
fn configtest_formats_quoted_values_expiry_and_octal_modes() {
    let config = legacy(
        r#"
        Home = /share\#name/$USER
        CallbackUpload "printf '# preserved'" # trailing comment
        CallbackDownload '/one two/three'
        DefaultRights 0600
        DirFakeMode 0400
        Download 1k
        IdleTimeOut 1h
        GMTTime +1
        Charset iso-8859-15
        ExpireDate '2099-01-02 12:00:00'
        "#,
    )
    .unwrap();
    let policy = config.evaluate(&identity()).unwrap();
    assert_eq!(policy.home, Path::new("/share#name/casey"));
    assert_eq!(
        policy.text(OptionName::CallbackUpload),
        Some("printf '# preserved'")
    );
    assert_eq!(
        policy.text(OptionName::CallbackDownload),
        Some("/one two/three")
    );
    assert!(policy.expiry().unwrap().unwrap() > std::time::SystemTime::now());
    assert_eq!(policy.charset().unwrap().name(), "ISO-8859-15");
    let mut printed = Vec::new();
    policy.print(&mut printed).unwrap();
    let printed = String::from_utf8(printed).unwrap();
    for line in [
        "DefaultRights = 0600",
        "Download = 1024 bytes/s",
        "IdleTimeOut = 3600s",
    ] {
        assert!(printed.contains(line), "{printed}");
    }
    assert!(!printed.contains("GMTTime"));
    assert!(
        legacy("Home relative")
            .unwrap()
            .evaluate(&identity())
            .is_err()
    );
    assert_eq!(
        legacy("ExpireDate")
            .unwrap()
            .evaluate(&identity())
            .unwrap()
            .expiry()
            .unwrap(),
        None
    );
    assert_eq!(
        expand_home("$HOME/$SSH_IP/${MSS_ABSENT_TEST_VALUE}", &identity()),
        "/home/casey/192.0.2.10/${MSS_ABSENT_TEST_VALUE}"
    );
}

#[test]
fn file_and_include_limits_reject_unbounded_policies() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("sftp_config");
    fs::write(&path, "x".repeat(MAX_FILE_BYTES + 1)).unwrap();
    assert!(format!("{:#}", Document::read(&path).unwrap_err()).contains("size limit"));
    fs::write(&path, [0xff]).unwrap();
    assert!(format!("{:#}", Document::read(&path).unwrap_err()).contains("UTF-8"));
    let fragment = directory.path().join("included_config");
    fs::write(&fragment, format!("#{}", "x".repeat(MAX_FILE_BYTES - 1))).unwrap();
    fs::write(&path, format!("Include {}\n", fragment.display()).repeat(5)).unwrap();
    assert!(format!("{:#}", Document::read(&path).unwrap_err()).contains("total size limit"));
    let yaml = directory.path().join("sftp_config.yaml");
    fs::write(&yaml, "version: 2\nrules: []").unwrap();
    assert!(format!("{:#}", Document::read(&yaml).unwrap_err()).contains("schema version"));
    assert!(Document::convert(&yaml, &path).is_err());
    assert!(Document::convert(&path, &path).is_err());
}

#[test]
fn rejects_documents_with_excessive_rule_and_pattern_counts() {
    let repeated = "StayAtHome true\n".repeat(MAX_STATEMENTS + 1);
    let error = legacy(&repeated).unwrap_err();
    assert!(error.to_string().contains("too many statements"));

    let option = || Statement::Option {
        option: OptionName::StayAtHome,
        args: vec!["true".into()],
        value: None,
    };
    let allowed = || Statement::Option {
        option: OptionName::Allow,
        args: vec!["all".into()],
        value: None,
    };
    let rule = |rules| Statement::Rule {
        section: Section::FileSpec,
        selector: Some("example".into()),
        rules,
        profile: None,
    };
    for (rules, expected) in [
        (
            (0..=MAX_STATEMENTS).map(|_| option()).collect(),
            "too many statements",
        ),
        (
            vec![rule((0..MAX_STATEMENTS).map(|_| option()).collect())],
            "too many statements",
        ),
        (
            vec![rule((0..=MAX_REGEXES).map(|_| allowed()).collect())],
            "too many FileSpec patterns",
        ),
    ] {
        let mut document = Document { version: 1, rules };
        assert!(
            document
                .prepare()
                .unwrap_err()
                .to_string()
                .contains(expected)
        );
    }

    let pattern = "x".repeat(MAX_REGEX_BYTES + 1);
    let error = legacy(&format!("<FileSpec example>\nAllow {pattern}\n</FileSpec>")).unwrap_err();
    assert!(format!("{error:#}").contains("FileSpec expression is too large"));
}

#[test]
fn include_chains_are_bounded_and_only_regular_configurations_are_read() {
    let fixture = tempdir().unwrap();
    let path = fixture.path();
    for depth in 0..MAX_DEPTH {
        fs::write(
            path.join(depth.to_string()),
            format!("Include {}\n", path.join((depth + 1).to_string()).display()),
        )
        .unwrap();
    }
    let error = Document::read(&path.join("0")).unwrap_err();
    assert!(format!("{error:#}").contains("too many nested includes"));
    let error = Document::read(&path.join("missing")).unwrap_err();
    assert!(format!("{error:#}").contains("resolve"));
    let error = Document::read(path).unwrap_err();
    assert!(format!("{error:#}").contains("must be a regular file"));
}

#[test]
fn conversion_rejects_output_too_large_to_read_without_creating_a_file() {
    let fixture = tempdir().unwrap();
    let source = fixture.path().join("sftp_config");
    let target = fixture.path().join("sftp_config.yaml");
    fs::write(
        &source,
        format!("Home /{}\n", "a".repeat(80)).repeat(10_000),
    )
    .unwrap();
    let error = Document::convert(&source, &target).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("converted YAML exceeds the size limit")
    );
    assert!(!target.exists());
}
