//! Executables whose arguments can be code they run, so allowing one with any
//! arguments allows anything.

use std::borrow::Cow;
#[cfg(debug_assertions)]
use std::cell::Cell;
use std::ops::Deref;

pub const SOURCE_DOT: &str = ".";
pub const PRIVILEGED_EXECUTABLES: &[&str] = &[
    "sudo", "doas", "su", "runuser", "pkexec", "run0", "sg", "setpriv",
];
pub const INDIRECT_EXECUTABLES: &[&str] = &["eval", "source", SOURCE_DOT];
/// Shells whose `-c` code is Bash, so Workcell's parser reads it faithfully.
pub const PARSED_SHELLS: &[&str] = &["bash", "sh"];
/// Other shells, whose code Bash's parser does not read faithfully, so any
/// code they are handed or read on stdin could run anything.
pub const UNPARSED_SHELLS: &[&str] = &[
    "ash", "dash", "zsh", "ksh", "ksh93", "mksh", "pdksh", "oksh", "loksh", "posh", "yash",
    "rbash", "csh", "tcsh", "fish", "nu", "elvish", "xonsh", "osh", "ysh",
];
/// Shells whose words never follow the POSIX shell's options, so any word
/// after the name may hand them code.
pub const WINDOWS_SHELLS: &[&str] = &["cmd", "powershell", "pwsh"];
pub const WRAPPERS: &[&str] = &["command", "builtin", "env", "xargs", "time", "coproc"];
/// Programs that run a command their words do not show where: a shell string,
/// another host, root, or namespace, a schedule, or a tracer. Any word after
/// the name may be that command.
pub const OPAQUE_RUNNERS: &[&str] = &[
    "watch",
    "strace",
    "ltrace",
    "valgrind",
    "script",
    "unshare",
    "fakeroot",
    "chroot",
    "systemd-run",
    "at",
    "batch",
    "nsenter",
    "bwrap",
    "firejail",
    "entr",
    "prlimit",
    "numactl",
    "hyperfine",
    "flatpak-spawn",
    "toolbox",
    "distrobox-enter",
];
pub const PAYLOAD_EXECUTABLES: &[&str] = &[
    "cd",
    "ash",
    "dash",
    "zsh",
    "ksh",
    "mksh",
    "yash",
    "csh",
    "tcsh",
    "fish",
    "nu",
    "busybox",
    "toybox",
    "cmd",
    "powershell",
    "pwsh",
    "awk",
    "gawk",
    "mawk",
    "nawk",
    "sed",
    "jq",
    "yq",
    "ssh",
    "sshpass",
    "rsh",
    "mosh",
    "expect",
    "tclsh",
    "wish",
    "osascript",
    "deno",
    "bun",
    "npx",
    "ts-node",
    "tsx",
    "parallel",
    "bc",
    "dc",
    "sqlite3",
    "psql",
    "mysql",
    "r",
    "rscript",
];
const VERSIONED_INTERPRETERS: &[&str] = &[
    "python",
    "pypy",
    "ipython",
    "jython",
    "micropython",
    "node",
    "nodejs",
    "perl",
    "raku",
    "ruby",
    "irb",
    "lua",
    "luajit",
    "php",
    "julia",
];
const END_OF_OPTIONS: &str = "--";
const LONG_OPTION: &str = "--";
const OPTION: char = '-';
const OPTION_VALUE: char = '=';
const ASSIGNMENT: char = '=';
const EXECUTABLE_SUFFIX: &str = ".exe";
const PATH_SEPARATORS: &[char] = &['/'];
const WINDOWS_PATH_SEPARATORS: &[char] = &['/', '\\'];
pub const HOST_PLATFORM: Platform = if cfg!(windows) {
    Platform::Windows
} else if cfg!(target_os = "macos") {
    Platform::MacOs
} else {
    Platform::Unix
};
const LOOKUP_COMMAND: &str = "command";
const LOOKUP_TYPE: &str = "type";
const LOOKUP_FLAGS: &[&str] = &["-v", "-V"];
const TYPE_FLAGS: &str = "afptP";
const GIT: &str = "git";
const TAR: &str = "tar";
const GIT_SWITCHES: &[&str] = &[
    "-p",
    "--paginate",
    "-P",
    "--no-pager",
    "--bare",
    "--no-replace-objects",
    "--no-lazy-fetch",
    "--no-optional-locks",
    "--no-advice",
    "--literal-pathspecs",
    "--glob-pathspecs",
    "--noglob-pathspecs",
    "--icase-pathspecs",
    "--exec-path",
    "--html-path",
    "--man-path",
    "--info-path",
];
const GIT_SHORT_VALUED: &[&str] = &["-C", "-c"];
const GIT_LONG_VALUED: &[&str] = &[
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--super-prefix",
    "--config-env",
    "--attr-source",
    "--exec-path",
    "--list-cmds",
];
/// Global options that make git run a program the line does not name: any
/// configuration can set a pager, an editor, a hook path, or an alias, and the
/// exec path is where git finds its subcommands.
const GIT_RUNNING_GLOBALS: &[&str] = &["-c", "--config-env", "--exec-path="];
const FD_EXEC_FLAGS: &[&str] = &["-x", "--exec", "-X", "--exec-batch"];
/// The one-letter options of fd that take a value, which ends a cluster.
const FD_VALUED: &str = "cdEejoStxX";
/// How a program that writes or deletes the files it lists, or runs another
/// command, takes the flags that make it: those that take the command as the
/// words after them or write or delete, those whose value is a command line,
/// and the one-letter options whose value is the rest of a cluster. A prefix
/// rule for the program says nothing about any of them.
struct CommandFlags {
    name: &'static str,
    flags: &'static [&'static str],
    command_lines: &'static [&'static str],
    valued: &'static str,
}

const COMMAND_FLAGS: &[CommandFlags] = &[
    CommandFlags {
        name: "find",
        flags: &[
            "-exec", "-execdir", "-ok", "-okdir", "-delete", "-fls", "-fprint", "-fprint0",
            "-fprintf",
        ],
        command_lines: &[],
        valued: "",
    },
    CommandFlags {
        name: "fd",
        flags: FD_EXEC_FLAGS,
        command_lines: &[],
        valued: FD_VALUED,
    },
    CommandFlags {
        name: "fdfind",
        flags: FD_EXEC_FLAGS,
        command_lines: &[],
        valued: FD_VALUED,
    },
    CommandFlags {
        name: "rg",
        flags: &[],
        command_lines: &["--pre", "--hostname-bin"],
        valued: "",
    },
    CommandFlags {
        name: "sort",
        flags: &[],
        command_lines: &["--compress-program"],
        valued: "",
    },
    CommandFlags {
        name: TAR,
        flags: &["--checkpoint-action"],
        command_lines: &[
            "-I",
            "--use-compress-program",
            "--to-command",
            "-F",
            "--info-script",
            "--new-volume-script",
            "--rsh-command",
            "--rmt-command",
        ],
        valued: "bCfFgHIKLNTVX",
    },
    CommandFlags {
        name: "rsync",
        flags: &[],
        command_lines: &["-e", "--rsh", "--rsync-path"],
        valued: "@BefMT",
    },
];
/// Words a program that runs a command for each file or line it finds puts
/// that file or line in place of.
const PLACEHOLDERS: &[&str] = &["{}", "{/}", "{//}", "{.}", "{/.}"];
/// The programs of `COMMAND_FLAGS` that put each file they find in place of
/// a placeholder in the command a flag runs.
const PLACEHOLDER_FILLERS: &[&str] = &["find", "fd", "fdfind"];
/// Programs that take shell code as the value of a flag anywhere among their
/// words: the flag letters and long flags.
const CODE_FLAGS: &[(&str, &str, &[&str])] = &[
    ("su", "c", &["--command", "--session-command"]),
    ("runuser", "c", &["--command", "--session-command"]),
    ("script", "c", &["--command"]),
];
const EVAL: &str = "eval";
const TRAP: &str = "trap";
/// Builtins that run code their words carry. Only `command` and `builtin`
/// run a builtin, so a word that a wrapper may start never is one.
pub const CODE_BUILTINS: &[&str] = &[EVAL, TRAP];
/// The `trap` options that print rather than set a trap.
const TRAP_PRINTS: &str = "lp";
/// `sg` runs its command string with `/bin/sh -c`, after the group and an
/// optional `-c`, and a lone `-` before the group asks for a login
/// environment.
const SG: &str = "sg";
const SG_CODE_FLAG: &str = "-c";
const LOGIN: &str = "-";
/// `hyperfine` times each operand as a shell command. Its options that take
/// a command, and those that take other values with how many words each
/// takes.
const HYPERFINE: &str = "hyperfine";
const HYPERFINE_CODE: &str = "spcS";
const HYPERFINE_VALUED: &[(char, usize)] = &[
    ('w', 1),
    ('m', 1),
    ('M', 1),
    ('r', 1),
    ('D', 1),
    ('u', 1),
    ('n', 1),
    ('L', 2),
    ('P', 3),
];
const HYPERFINE_LONG_CODE: &[&str] = &[
    "--setup",
    "--prepare",
    "--conclude",
    "--cleanup",
    "--shell",
    "--reference",
];
const HYPERFINE_LONG_VALUED: &[(&str, usize)] = &[
    ("--warmup", 1),
    ("--min-runs", 1),
    ("--max-runs", 1),
    ("--runs", 1),
    ("--parameter-step-size", 1),
    ("--style", 1),
    ("--sort", 1),
    ("--time-unit", 1),
    ("--export-asciidoc", 1),
    ("--export-csv", 1),
    ("--export-json", 1),
    ("--export-markdown", 1),
    ("--export-orgmode", 1),
    ("--output", 1),
    ("--input", 1),
    ("--command-name", 1),
    ("--reference-name", 1),
    ("--parameter-list", 2),
    ("--parameter-scan", 3),
];
/// `entr -s` runs its first operand with the user's shell; without it, its
/// operands are the words of the command.
const ENTR: &str = "entr";
const ENTR_SHELL: char = 's';
const SUDO: &str = "sudo";
const SYSTEMD_RUN: &str = "systemd-run";
/// The keys of a systemd unit property whose value is a command line start
/// with this, and the characters that may prefix that command line.
const EXEC_PROPERTY: &str = "Exec";
const EXEC_PREFIXES: &[char] = &['@', '-', ':', '+', '!', '|'];
const TOOLBOX: &str = "toolbox";
const TOOLBOX_ENTER: &str = "enter";
/// GNU `parallel` runs the words before its first argument separator as a
/// shell command, each argument in place of a replacement string or after
/// the command, and each argument as a command when there is none. It reads
/// arguments from stdin unless a separator or `-a` names others.
pub const PARALLEL: &str = "parallel";
const PARALLEL_VALUED: &str = "adEIjLnNPsSC";
const PARALLEL_LONG_VALUED: &[&str] = &[
    "--arg-file",
    "--arg-file-sep",
    "--arg-sep",
    "--basefile",
    "--bf",
    "--block",
    "--block-size",
    "--colsep",
    "--delay",
    "--delimiter",
    "--env",
    "--filter",
    "--halt",
    "--halt-on-error",
    "--header",
    "--id",
    "--joblog",
    "--jobs",
    "--limit",
    "--load",
    "--match",
    "--max-args",
    "--max-chars",
    "--max-procs",
    "--max-replace-args",
    "--memfree",
    "--memsuspend",
    "--nice",
    "--recend",
    "--recstart",
    "--res",
    "--results",
    "--retries",
    "--return",
    "--rpl",
    "--semaphorename",
    "--ssh",
    "--sshdelay",
    "--sshlogin",
    "--sshloginfile",
    "--slf",
    "--tag-string",
    "--tagstring",
    "--termseq",
    "--timeout",
    "--tmpdir",
    "--transferfile",
    "--tf",
    "--wd",
    "--workdir",
];
/// Its options that read arguments from a file, those that take a command,
/// and those that change how it finds arguments or replacement strings, so
/// the command it builds is unknown.
const PARALLEL_ARGUMENT_FILE: char = 'a';
const PARALLEL_LONG_ARGUMENT_FILE: &str = "--arg-file";
const PARALLEL_LONG_CODE: &[&str] = &["--ssh"];
const PARALLEL_LONG_REDEFINING: &[&str] = &["--rpl", "--arg-sep", "--arg-file-sep"];
const PARALLEL_REPLACE: char = 'I';
const PARALLEL_OPTIONAL_REPLACE: char = 'i';
const PARALLEL_LONG_REPLACE: &str = "--replace";
const PARALLEL_LONG_PIPES: &[&str] = &["--pipe", "--pipepart"];
const PARALLEL_ARGUMENTS: &[&str] = &[":::", ":::+"];
const PARALLEL_FILES: &[&str] = &["::::", "::::+"];
const REPLACEMENT_OPEN: char = '{';
const REPLACEMENT_CLOSE: char = '}';
const SINGLE_QUOTE: char = '\'';
const PERL_REPLACEMENT: &str = "{=";
/// The most characters a replacement string `parallel` fills in is read for.
const MAX_REPLACEMENT_CHARS: usize = 64;
/// Shell code that stands for one argument `parallel` fills in: a word that
/// does not decode.
const PARALLEL_ARGUMENT: &str = "\"$1\"";
/// How a program that starts a shell when no word names a command takes the
/// words before that command: the letters and long options that take the
/// next word as their value, how many operands come first, and the options
/// without which it starts no shell, empty when it always may. With one of
/// those, the command is shell code. Options that take a command line,
/// whose values are read too.
struct ShellStarter {
    name: &'static str,
    valued: &'static str,
    long_valued: &'static [&'static str],
    operands: usize,
    shell: &'static str,
    long_shell: &'static [&'static str],
    command_lines: &'static str,
    long_command_lines: &'static [&'static str],
}

impl ShellStarter {
    const fn new(name: &'static str, valued: &'static str, long: &'static [&'static str]) -> Self {
        Self {
            name,
            valued,
            long_valued: long,
            operands: 0,
            shell: "",
            long_shell: &[],
            command_lines: "",
            long_command_lines: &[],
        }
    }

    const fn operands(self, operands: usize) -> Self {
        Self { operands, ..self }
    }

    const fn shell(self, shell: &'static str, long: &'static [&'static str]) -> Self {
        Self {
            shell,
            long_shell: long,
            ..self
        }
    }

    const fn command_lines(self, letters: &'static str, long: &'static [&'static str]) -> Self {
        Self {
            command_lines: letters,
            long_command_lines: long,
            ..self
        }
    }

    /// Whether an option can hand it code: one that makes a shell run its
    /// command, or one that takes a command line.
    fn hands_code(&self) -> bool {
        !(self.shell.is_empty()
            && self.long_shell.is_empty()
            && self.command_lines.is_empty()
            && self.long_command_lines.is_empty())
    }
}

const SU_VALUED: &[&str] = &[
    "--command",
    "--session-command",
    "--group",
    "--supp-group",
    "--shell",
    "--whitelist-environment",
];
const SHELL_STARTERS: &[ShellStarter] = &[
    ShellStarter::new("su", "cgGsw", SU_VALUED).operands(1),
    ShellStarter::new("runuser", "cgGsuw", SU_VALUED).operands(1),
    ShellStarter::new(
        "script",
        "cEIOBTmo",
        &[
            "--command",
            "--echo",
            "--log-in",
            "--log-out",
            "--log-io",
            "--log-timing",
            "--logging-format",
            "--output-limit",
        ],
    )
    .operands(1),
    ShellStarter::new(
        SUDO,
        "CDghpRrTtUu",
        &[
            "--close-from",
            "--chdir",
            "--group",
            "--host",
            "--prompt",
            "--chroot",
            "--role",
            "--type",
            "--command-timeout",
            "--other-user",
            "--user",
        ],
    )
    .shell("is", &["--login", "--shell"]),
    ShellStarter::new("doas", "Cu", &[]).shell("s", &[]),
    ShellStarter::new(
        "run0",
        "uDg",
        &[
            "--user",
            "--group",
            "--chdir",
            "--unit",
            "--property",
            "--description",
            "--slice",
            "--nice",
            "--setenv",
            "--machine",
            "--background",
            "--shell-prompt-prefix",
        ],
    )
    .command_lines("", &["--property"]),
    ShellStarter::new("pkexec", "", &["--user"]),
    ShellStarter::new("chroot", "", &["--userspec", "--groups"]).operands(1),
    ShellStarter::new("nsenter", "tSG", &["--target", "--setuid", "--setgid"]),
    ShellStarter::new(
        "unshare",
        "SGRw",
        &[
            "--setuid",
            "--setgid",
            "--root",
            "--wd",
            "--propagation",
            "--setgroups",
            "--map-user",
            "--map-group",
            "--map-users",
            "--map-groups",
        ],
    ),
    ShellStarter::new("fakeroot", "lisb", &["--lib", "--faked"]),
    ShellStarter::new("firejail", "", &[]),
    ShellStarter::new("distrobox-enter", "n", &["--name", "--additional-flags"]).operands(1),
    ShellStarter::new(
        SYSTEMD_RUN,
        "pEuMH",
        &[
            "--unit",
            "--property",
            "--description",
            "--slice",
            "--setenv",
            "--uid",
            "--gid",
            "--nice",
            "--working-directory",
            "--machine",
            "--host",
            "--service-type",
            "--on-active",
            "--on-boot",
            "--on-startup",
            "--on-unit-active",
            "--on-unit-inactive",
            "--on-calendar",
            "--timer-property",
            "--path-property",
            "--socket-property",
        ],
    )
    .shell("S", &["--shell"])
    .command_lines("p", &["--property"]),
];
const WATCH: &str = "watch";
/// The options of `watch` that take the next word as their value, and those
/// that make it run its words as a command rather than a shell string.
const WATCH_VALUED: &str = "nq";
const WATCH_LONG_VALUED: &[&str] = &["--interval", "--equexit"];
const WATCH_EXEC: char = 'x';
const WATCH_LONG_EXEC: &str = "--exec";
const CODE_SEPARATOR: &str = " ";
const SSH: &str = "ssh";
/// The one-letter options of `ssh` that take a value, the one whose value
/// is a configuration line, and the keys of those whose value is a command
/// it or the remote host runs.
const SSH_VALUED: &str = "BbcDEeFIiJLlmOoPpQRSWw";
const SSH_CONFIGURATION: char = 'o';
const SSH_COMMAND_KEYS: &[&str] = &[
    "ProxyCommand",
    "LocalCommand",
    "RemoteCommand",
    "KnownHostsCommand",
];
pub const XARGS: &str = "xargs";
/// The `xargs` options that name the word it replaces with each line, and
/// the word `-i` and `--replace` replace when they name none.
const XARGS_REPLACE: char = 'I';
const XARGS_OPTIONAL_REPLACE: char = 'i';
const XARGS_LONG_REPLACE: &str = "--replace";
const XARGS_DEFAULT_REPLACE: &str = "{}";

/// How a platform finds a program by name: macOS and Windows look it up on
/// file systems that ignore case by default, and Windows also runs `git.exe`
/// for `git` and separates directories with `\`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Unix,
    MacOs,
    Windows,
}

/// The words of a command, `None` for one that does not decode, and which of
/// those may become any number of words, as an unquoted `$x` or a glob may.
/// Built from the words alone, every word that does not decode may.
#[derive(Debug, Clone, Copy)]
pub struct Words<'s, 'a> {
    texts: &'s [Option<&'a str>],
    spreads: &'s [bool],
}

impl<'s, 'a> Words<'s, 'a> {
    /// `spreads` marks, for each word, whether it may become any number of words.
    pub fn new(texts: &'s [Option<&'a str>], spreads: &'s [bool]) -> Self {
        Self { texts, spreads }
    }

    /// The words from `start` on.
    pub fn after(self, start: usize) -> Self {
        Self {
            texts: self.texts.get(start..).unwrap_or_default(),
            spreads: self.spreads.get(start..).unwrap_or_default(),
        }
    }

    /// Whether the word at `index` does not decode and may become any number
    /// of words.
    pub fn spreads(&self, index: usize) -> bool {
        self.texts.get(index).is_some_and(Option::is_none)
            && self.spreads.get(index).copied().unwrap_or(true)
    }
}

impl<'s, 'a> From<&'s [Option<&'a str>]> for Words<'s, 'a> {
    fn from(texts: &'s [Option<&'a str>]) -> Self {
        Self::new(texts, &[])
    }
}

impl<'a> Deref for Words<'_, 'a> {
    type Target = [Option<&'a str>];

    fn deref(&self) -> &Self::Target {
        self.texts
    }
}

/// How a program that runs another command reads the words before it: the
/// options it takes, how many operands come before the command, and the flags
/// that hand it shell code instead.
pub struct Runner {
    name: &'static str,
    /// Whether it leaves what the command does alone, changing only its
    /// limits, priority, buffering, session, or lock, so a rule for the
    /// command covers it too.
    transparent: bool,
    switches: &'static str,
    valued: &'static str,
    /// Options whose value, when given, is attached: `-l2`, `--max-lines=2`.
    optional: &'static str,
    long_switches: &'static [&'static str],
    long_valued: &'static [&'static str],
    long_optional: &'static [&'static str],
    shell: &'static str,
    long_shell: &'static [&'static str],
    /// Options that write a file or hand the command's environment something
    /// it does not show, so a rule for the command no longer covers it.
    effects: &'static str,
    long_effects: &'static [&'static str],
    operands: usize,
    assignments: bool,
    numeric_switches: bool,
    /// Whether a lone `-` is an option, as `env -` is `env -i`.
    lone_dash: bool,
}

impl Runner {
    const fn new(name: &'static str, transparent: bool) -> Self {
        Self {
            name,
            transparent,
            switches: "",
            valued: "",
            optional: "",
            long_switches: &[],
            long_valued: &[],
            long_optional: &[],
            shell: "",
            long_shell: &[],
            effects: "",
            long_effects: &[],
            operands: 0,
            assignments: false,
            numeric_switches: false,
            lone_dash: false,
        }
    }

    const fn effects(self, effects: &'static str, long: &'static [&'static str]) -> Self {
        Self {
            effects,
            long_effects: long,
            ..self
        }
    }

    const fn optional(self, optional: &'static str, long: &'static [&'static str]) -> Self {
        Self {
            optional,
            long_optional: long,
            ..self
        }
    }

    const fn lone_dash(self) -> Self {
        Self {
            lone_dash: true,
            ..self
        }
    }

    const fn switches(self, switches: &'static str, long: &'static [&'static str]) -> Self {
        Self {
            switches,
            long_switches: long,
            ..self
        }
    }

    const fn valued(self, valued: &'static str, long: &'static [&'static str]) -> Self {
        Self {
            valued,
            long_valued: long,
            ..self
        }
    }

    const fn shell(self, shell: &'static str, long: &'static [&'static str]) -> Self {
        Self {
            shell,
            long_shell: long,
            ..self
        }
    }

    const fn operands(self, operands: usize) -> Self {
        Self { operands, ..self }
    }

    const fn assignments(self) -> Self {
        Self {
            assignments: true,
            ..self
        }
    }

    const fn numeric_switches(self) -> Self {
        Self {
            numeric_switches: true,
            ..self
        }
    }

    pub fn transparent(&self) -> bool {
        self.transparent
    }

    /// Whether an option can hand it shell code.
    fn hands_code(&self) -> bool {
        !self.shell.is_empty() || !self.long_shell.is_empty()
    }

    /// Where the command it runs starts in `words`, whose first is the
    /// runner's own name. A value or operand that does not decode is still
    /// one word it takes, unless it may become several. Where an option or an
    /// operand may stand, one that does not decode is read as the operand, and
    /// the command may also start anywhere past it.
    pub fn inner(&self, words: Words<'_, '_>) -> Inner {
        self.scan(words).0
    }

    /// Where the command starts when the runner only changes how it runs and
    /// none of its options writes a file or hands the command anything, so a
    /// rule for the command covers the whole line.
    pub fn passes_to(&self, words: Words<'_, '_>) -> Option<usize> {
        match self.scan(words) {
            (Inner::At(start), false) if self.transparent => Some(start),
            _ => None,
        }
    }

    /// `inner`, and whether an option with an effect of its own came first.
    fn scan(&self, words: Words<'_, '_>) -> (Inner, bool) {
        let mut index = 1;
        let mut effects = false;
        let mut undecoded = None;
        while let Some(&word) = words.get(index) {
            step();
            let Some(word) = word else {
                if self.operands == 0 {
                    return (Inner::Undecoded(index), effects);
                }
                undecoded = Some(index);
                break;
            };
            if word == END_OF_OPTIONS {
                index += 1;
                break;
            }
            if !word.starts_with(OPTION) || word.len() == 1 && !self.lone_dash {
                break;
            }
            if self.hands_shell_code(word) {
                return (Inner::Code(index), effects);
            }
            let Some(taken) = self.option_words(word) else {
                return (Inner::Unknown, effects);
            };
            effects |= self.has_effect(word);
            if let Some(value) = (index + 1..index + taken).find(|&value| words.spreads(value)) {
                return (Inner::Spread(value), effects);
            }
            index += taken;
        }
        for _ in 0..self.operands {
            match words.get(index) {
                Some(_) if words.spreads(index) => return (Inner::Spread(index), effects),
                Some(_) => index += 1,
                None => return (Inner::Absent, effects),
            }
        }
        if words
            .get(index)
            .copied()
            .flatten()
            .is_some_and(|word| self.hands_shell_code(word))
        {
            return (Inner::Code(index), effects);
        }
        if self.assignments {
            while words.get(index).copied().flatten().is_some_and(assignment) {
                index += 1;
            }
        }
        let inner = match (words.get(index), undecoded) {
            (Some(Some(_)), Some(from)) => Inner::Operand { at: index, from },
            (Some(Some(_)), None) => Inner::At(index),
            (Some(None), _) => Inner::Undecoded(index),
            (None, _) => Inner::Absent,
        };
        (inner, effects)
    }

    /// Whether an option the runner takes is one with an effect of its own.
    fn has_effect(&self, word: &str) -> bool {
        if let Some(long) = word.strip_prefix(LONG_OPTION) {
            let flag = long.split_once(OPTION_VALUE).map_or(long, |(flag, _)| flag);
            return self
                .long_effects
                .iter()
                .any(|effect| effect.strip_prefix(LONG_OPTION) == Some(flag));
        }
        for letter in word.chars().skip(1) {
            if self.effects.contains(letter) {
                return true;
            }
            if self.valued.contains(letter) || self.optional.contains(letter) {
                return false;
            }
        }
        false
    }

    /// How many words an option takes, itself included, or `None` when the
    /// runner does not know it or it hands shell code.
    fn option_words(&self, word: &str) -> Option<usize> {
        if self.numeric_switches && decimal(&word[1..]) {
            return Some(1);
        }
        if let Some(long) = word.strip_prefix(LONG_OPTION) {
            let (flag, attached) = match long.split_once(OPTION_VALUE) {
                Some((flag, _)) => (&word[..LONG_OPTION.len() + flag.len()], true),
                None => (word, false),
            };
            return if self.long_valued.contains(&flag) {
                Some(if attached { 1 } else { 2 })
            } else if self.long_optional.contains(&flag)
                || self.long_switches.contains(&flag) && !attached
            {
                Some(1)
            } else {
                None
            };
        }
        for (offset, letter) in word.char_indices().skip(1) {
            if self.valued.contains(letter) {
                return Some(if offset + letter.len_utf8() == word.len() {
                    2
                } else {
                    1
                });
            }
            if self.optional.contains(letter) {
                return Some(1);
            }
            if !self.switches.contains(letter) {
                return None;
            }
        }
        Some(1)
    }

    fn hands_shell_code(&self, word: &str) -> bool {
        match word.strip_prefix(LONG_OPTION) {
            Some(long) => {
                let flag = long.split_once(OPTION_VALUE).map_or(long, |(flag, _)| flag);
                self.long_shell
                    .iter()
                    .any(|shell| shell.strip_prefix(LONG_OPTION) == Some(flag))
            }
            None => word
                .strip_prefix(OPTION)
                .is_some_and(|cluster| cluster.chars().any(|letter| self.shell.contains(letter))),
        }
    }
}

/// Where the command a runner runs starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inner {
    At(usize),
    /// It runs no command, as `nice` alone prints the niceness.
    Absent,
    /// The command may start at this word, which does not decode, or past it.
    Undecoded(usize),
    /// A value it takes at this word may become any number of words, so the
    /// command starts in it or past it.
    Spread(usize),
    /// The command starts at `at` when the word at `from`, which does not
    /// decode, is the operand it stands where. As an option, it may start
    /// anywhere past it.
    Operand {
        at: usize,
        from: usize,
    },
    /// The option at this word hands it shell code, so the command is hidden
    /// among the words after its name.
    Code(usize),
    /// An option it does not know hides the command among the words after
    /// its name.
    Unknown,
}

const RUNNERS: &[Runner] = &[
    Runner::new("timeout", true)
        .switches("v", &["--preserve-status", "--foreground", "--verbose"])
        .valued("ks", &["--kill-after", "--signal"])
        .operands(1),
    Runner::new("exec", false)
        .switches("cl", &[])
        .valued("a", &[]),
    Runner::new("nohup", true),
    Runner::new("nice", true)
        .valued("n", &["--adjustment"])
        .numeric_switches(),
    Runner::new("stdbuf", true).valued("ioe", &["--input", "--output", "--error"]),
    Runner::new("setsid", false).switches("cfw", &["--ctty", "--fork", "--wait"]),
    Runner::new("flock", false)
        .switches(
            "sxeunoF",
            &[
                "--shared",
                "--exclusive",
                "--unlock",
                "--nonblock",
                "--nb",
                "--close",
                "--no-fork",
                "--verbose",
            ],
        )
        .valued("wE", &["--timeout", "--wait", "--conflict-exit-code"])
        .shell("c", &["--command"])
        .operands(1),
    Runner::new("ionice", true)
        .switches("t", &["--ignore"])
        .valued("cn", &["--class", "--classdata"]),
    Runner::new("chrt", true)
        .switches(
            "bdfiorRv",
            &[
                "--batch",
                "--deadline",
                "--fifo",
                "--idle",
                "--other",
                "--rr",
                "--reset-on-fork",
                "--verbose",
            ],
        )
        .valued(
            "TPD",
            &["--sched-runtime", "--sched-period", "--sched-deadline"],
        )
        .operands(1),
    Runner::new("taskset", true)
        .switches("c", &["--cpu-list"])
        .operands(1),
    Runner::new("chronic", true).switches("ev", &[]),
    Runner::new("ifne", true).switches("n", &[]),
    Runner::new("unbuffer", true).switches("p", &[]),
    Runner::new("caffeinate", true)
        .switches("disum", &[])
        .valued("tw", &[]),
    Runner::new("busybox", true),
    Runner::new("toybox", true),
    Runner::new("eatmydata", true),
    Runner::new("xvfb-run", true)
        .switches(
            "adl",
            &["--auto-servernum", "--auto-display", "--listen-tcp"],
        )
        .valued(
            "efnpsw",
            &[
                "--error-file",
                "--auth-file",
                "--server-num",
                "--xauth-protocol",
                "--server-args",
                "--wait",
            ],
        )
        .effects(
            "efls",
            &[
                "--error-file",
                "--auth-file",
                "--listen-tcp",
                "--server-args",
            ],
        ),
    Runner::new("env", false)
        .switches("i0v", &["--ignore-environment", "--null", "--debug"])
        .valued("uC", &["--unset", "--chdir"])
        .shell("S", &["--split-string"])
        .assignments()
        .lone_dash(),
    Runner::new("xargs", false)
        .switches(
            "0rtpxo",
            &[
                "--null",
                "--no-run-if-empty",
                "--verbose",
                "--interactive",
                "--exit",
                "--open-tty",
                "--show-limits",
            ],
        )
        .valued(
            "adEILnPs",
            &[
                "--arg-file",
                "--delimiter",
                "--max-args",
                "--max-procs",
                "--max-chars",
                "--process-slot-var",
            ],
        )
        .optional("eil", &["--eof", "--replace", "--max-lines"]),
    Runner::new("time", false).switches("p", &[]),
    Runner::new("command", false).switches("p", &[]),
    Runner::new("builtin", false),
];

/// The runner a name starts, when its words before the command are known.
pub fn runner(name: &str) -> Option<&'static Runner> {
    RUNNERS.iter().find(|runner| runner.name == name)
}

/// A runner that only changes how the command it runs is scheduled, limited,
/// or buffered.
pub fn transparent_runner(name: &str) -> Option<&'static Runner> {
    runner(name).filter(|runner| runner.transparent)
}

/// Whether a name is a program that runs a command from its words, whatever
/// the rest of the table says of it.
pub fn is_runner(name: &str) -> bool {
    runner(name).is_some() || OPAQUE_RUNNERS.contains(&name)
}

/// The interpreter a name runs, reading `python3` and `python3.12` as `python`.
pub fn versioned_interpreter(name: &str) -> Option<&'static str> {
    VERSIONED_INTERPRETERS.iter().copied().find(|interpreter| {
        name.strip_prefix(interpreter).is_some_and(|version| {
            version.is_empty()
                || version.starts_with(|character: char| character.is_ascii_digit())
                    && version
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || byte == b'.')
        })
    })
}

/// Whether the words after this executable can be code it runs: a shell, an
/// interpreter, a wrapper, a runner, or a privileged or indirect command.
pub fn runs_given_code(name: &str) -> bool {
    [
        PRIVILEGED_EXECUTABLES,
        INDIRECT_EXECUTABLES,
        PARSED_SHELLS,
        UNPARSED_SHELLS,
        WINDOWS_SHELLS,
        WRAPPERS,
        PAYLOAD_EXECUTABLES,
    ]
    .iter()
    .any(|names| names.contains(&name))
        || is_runner(name)
        || versioned_interpreter(name).is_some()
}

/// The name a platform finds an executable by when matching rules that
/// restrain it: the last part of its path, which on macOS and Windows ignores
/// case and a `.exe` suffix. It borrows unless case has to fold.
pub fn restrained_name(executable: &str, platform: Platform) -> Cow<'_, str> {
    let separators = if platform == Platform::Windows {
        WINDOWS_PATH_SEPARATORS
    } else {
        PATH_SEPARATORS
    };
    let name = executable
        .rsplit(separators)
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(executable);
    folded_name(name, platform)
}

/// A name as `platform` compares it: on macOS and Windows without case, and
/// on Windows without a `.exe` suffix. Folding by Unicode lowercase can join
/// names a file system keeps apart, which only makes a rule that restrains
/// one reach the other.
pub fn folded_name(name: &str, platform: Platform) -> Cow<'_, str> {
    if platform == Platform::Unix {
        return Cow::Borrowed(name);
    }
    let stem = name
        .len()
        .checked_sub(EXECUTABLE_SUFFIX.len())
        .filter(|&stem| stem > 0 && platform == Platform::Windows)
        .filter(|&stem| {
            name.get(stem..)
                .is_some_and(|suffix| suffix.eq_ignore_ascii_case(EXECUTABLE_SUFFIX))
        })
        .map_or(name, |stem| &name[..stem]);
    if stem
        .chars()
        .all(|character| character.to_lowercase().eq([character]))
    {
        Cow::Borrowed(stem)
    } else {
        Cow::Owned(stem.to_lowercase())
    }
}

/// Where in `arguments`, the words after the executable, a flag of
/// `COMMAND_FLAGS` or a git global option makes it run a command or write,
/// or `None` when none does. A word that does not decode is left to the
/// caller, which already cannot review it.
pub fn command_flag(executable: &str, arguments: &[Option<&str>]) -> Option<usize> {
    if executable == GIT {
        let (globals, _) = git_globals(arguments);
        return globals
            .iter()
            .position(|global| {
                GIT_RUNNING_GLOBALS.iter().any(|running| {
                    running
                        .strip_suffix(OPTION_VALUE)
                        .map_or(global.flag == *running, |flag| {
                            global.flag == flag && global.attached
                        })
                })
            })
            .map(|position| globals[..position].iter().map(GitGlobal::words).sum());
    }
    let program = command_flags(executable)?;
    arguments.iter().enumerate().find_map(|(index, word)| {
        step();
        let word = (*word)?;
        let names = |flags| {
            if executable == TAR && index == 0 && !word.starts_with(OPTION) {
                names_flag(&format!("{OPTION}{word}"), flags, "")
            } else {
                names_flag(word, flags, program.valued)
            }
        };
        (names(program.flags) || names(program.command_lines)).then_some(index)
    })
}

fn command_flags(executable: &str) -> Option<&'static CommandFlags> {
    COMMAND_FLAGS
        .iter()
        .find(|program| program.name == executable)
}

/// Where a program finds the shell code it is handed among the words after
/// its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeSource {
    /// In the value of a flag anywhere among them, so a later word of the
    /// same name finds no code the first did not.
    AnyFlag,
    /// Where its own options and operands place it.
    Placed,
}

/// Where the program `name` finds the shell code it is handed, or `None`
/// when it is handed none.
pub fn code_source(name: &str) -> Option<CodeSource> {
    if CODE_FLAGS.iter().any(|(program, ..)| *program == name) || command_flags(name).is_some() {
        return Some(CodeSource::AnyFlag);
    }
    let placed = [SSH, WATCH, HYPERFINE, ENTR, SG, PARALLEL].contains(&name)
        || CODE_BUILTINS.contains(&name)
        || runner(name).is_some_and(Runner::hands_code)
        || ShellStarter::find(name).is_some_and(ShellStarter::hands_code);
    placed.then_some(CodeSource::Placed)
}

/// Each piece of shell code `words` hand the program they start, whose name
/// is `name`: the value of a flag that takes code or a command line, the
/// command string `watch` or `sg` runs, the commands `hyperfine` times, the
/// first operand `entr -s` runs, the words `eval` joins, the code `trap`
/// sets, or the command `ssh` hands the remote host and those its
/// configuration options run. `None` stands for code that does not decode.
pub fn handed_code<'a>(name: &str, words: Words<'_, 'a>) -> Vec<Option<Cow<'a, str>>> {
    let joined_from = |start: Option<usize>| {
        start
            .filter(|&start| start < words.len())
            .map(|start| joined(&words[start..]))
            .into_iter()
            .collect()
    };
    match name {
        SSH => return ssh_code(words),
        WATCH => return joined_from(watch_command(words)),
        EVAL => {
            let start = 1 + usize::from(words.get(1) == Some(&Some(END_OF_OPTIONS)));
            return joined_from(Some(start));
        }
        SG => return joined_from(sg_command(words)),
        TRAP => return trap_code(words),
        HYPERFINE => return hyperfine_code(words),
        ENTR => return entr_code(words),
        PARALLEL => return parallel(words).code,
        _ => {}
    }
    if let Some(starter) = ShellStarter::find(name).filter(|starter| starter.hands_code()) {
        return started_code(starter, words);
    }
    if let Some(runner) = runner(name) {
        return match runner.hands_code().then(|| runner.inner(words)) {
            Some(Inner::Code(index)) => vec![flag_value(words, index, runner.shell)],
            _ => Vec::new(),
        };
    }
    if let Some((_, letters, long)) = CODE_FLAGS.iter().find(|(program, ..)| *program == name) {
        return code_flags(words, letters, long, "");
    }
    let Some(program) = command_flags(name) else {
        return Vec::new();
    };
    let letters: String = program
        .command_lines
        .iter()
        .filter_map(|flag| flag.strip_prefix(OPTION))
        .filter(|letter| letter.len() == 1)
        .collect();
    code_flags(words, &letters, program.command_lines, program.valued)
}

/// The values of the flags among `words` that take code: one of `letters`
/// in a cluster, where a letter of `valued` before it takes the rest, or one
/// of the `long` flags, which GNU tools accept cut short. Every word is read,
/// past `--` too, which can only find more code.
fn code_flags<'a>(
    words: Words<'_, 'a>,
    letters: &str,
    long: &[&str],
    valued: &str,
) -> Vec<Option<Cow<'a, str>>> {
    words
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, word)| {
            word.is_some_and(|word| match word.strip_prefix(LONG_OPTION) {
                Some(_) => names_flag(word, long, ""),
                None => code_letter(word, letters, valued).is_some(),
            })
        })
        .map(|(index, _)| flag_value(words, index, letters))
        .collect()
}

/// Where in a one-letter cluster a letter of `letters` stands, unless a
/// letter of `valued` before it takes the rest of the cluster.
fn code_letter(word: &str, letters: &str, valued: &str) -> Option<usize> {
    let cluster = word.strip_prefix(OPTION)?;
    for (offset, letter) in cluster.char_indices() {
        if letters.contains(letter) {
            return Some(OPTION.len_utf8() + offset);
        }
        if valued.contains(letter) {
            return None;
        }
    }
    None
}

/// The value of the flag at `index`: after its `=`, the rest of its cluster
/// after the letter of `letters`, or the next word.
fn flag_value<'a>(words: Words<'_, 'a>, index: usize, letters: &str) -> Option<Cow<'a, str>> {
    let word = words.get(index).copied().flatten()?;
    let next = || words.get(index + 1).copied().flatten().map(Cow::Borrowed);
    if word.starts_with(LONG_OPTION) {
        return match word.split_once(OPTION_VALUE) {
            Some((_, value)) => Some(Cow::Borrowed(value)),
            None => next(),
        };
    }
    let attached = code_letter(word, letters, "")
        .map(|offset| &word[offset + 1..])
        .unwrap_or_default();
    if attached.is_empty() {
        next()
    } else {
        Some(Cow::Borrowed(attached))
    }
}

/// The code `ssh` runs: the value of a configuration option that names a
/// command, and the words from the first operand after the destination,
/// which the remote shell runs. Options may follow the destination until
/// `--`. A word that does not decode may be either, or move the destination
/// anywhere.
fn ssh_code<'a>(words: Words<'_, 'a>) -> Vec<Option<Cow<'a, str>>> {
    let mut code = Vec::new();
    let mut destination = false;
    let mut options = true;
    let mut index = 1;
    while let Some(&word) = words.get(index) {
        step();
        let Some(word) = word else {
            code.push(None);
            return code;
        };
        if options && word == END_OF_OPTIONS {
            options = false;
            index += 1;
            continue;
        }
        let Some(cluster) = word
            .strip_prefix(OPTION)
            .filter(|cluster| options && !cluster.is_empty())
        else {
            if destination {
                code.push(joined(&words[index..]));
                return code;
            }
            destination = true;
            index += 1;
            continue;
        };
        index += 1;
        let Some((offset, letter)) = cluster
            .char_indices()
            .find(|(_, letter)| SSH_VALUED.contains(*letter))
        else {
            continue;
        };
        let attached = &cluster[offset + letter.len_utf8()..];
        let value = if attached.is_empty() {
            index += 1;
            words.get(index - 1).copied().flatten()
        } else {
            Some(attached)
        };
        if letter == SSH_CONFIGURATION {
            match value {
                Some(line) => {
                    code.extend(configured_command(line).map(|code| Some(Cow::Borrowed(code))))
                }
                None => code.push(None),
            }
        }
    }
    code
}

/// Where the command string `sg` runs starts.
fn sg_command(words: Words<'_, '_>) -> Option<usize> {
    let group = 1 + usize::from(words.get(1) == Some(&Some(LOGIN)));
    words.get(group)?;
    Some(group + 1 + usize::from(words.get(group + 1) == Some(&Some(SG_CODE_FLAG))))
}

/// The code `trap` sets: its first operand, when a signal may follow it and
/// it is not `-`, which resets them.
fn trap_code<'a>(words: Words<'_, 'a>) -> Vec<Option<Cow<'a, str>>> {
    let start = match words.get(1).copied() {
        Some(Some(END_OF_OPTIONS)) => 2,
        Some(Some(option))
            if option.len() > 1
                && option.strip_prefix(OPTION).is_some_and(|letters| {
                    letters.chars().all(|letter| TRAP_PRINTS.contains(letter))
                }) =>
        {
            return Vec::new();
        }
        _ => 1,
    };
    match words.get(start..).unwrap_or_default() {
        [Some(LOGIN), ..] | [] => Vec::new(),
        [_] if !words.spreads(start) => Vec::new(),
        [code, ..] => vec![code.map(Cow::Borrowed)],
    }
}

/// The commands `hyperfine` runs: each operand, and the value of each
/// option that takes a command. An option it does not know takes no value.
fn hyperfine_code<'a>(words: Words<'_, 'a>) -> Vec<Option<Cow<'a, str>>> {
    let mut code = Vec::new();
    let mut options = true;
    let mut index = 1;
    while let Some(&word) = words.get(index) {
        step();
        index += 1;
        let Some(option) =
            word.filter(|word| options && word.len() > 1 && word.starts_with(OPTION))
        else {
            code.push(word.map(Cow::Borrowed));
            continue;
        };
        if option == END_OF_OPTIONS {
            options = false;
            continue;
        }
        let value = || words.get(index).copied().flatten().map(Cow::Borrowed);
        if let Some(long) = option.strip_prefix(LONG_OPTION) {
            let (flag, attached) = match long.split_once(OPTION_VALUE) {
                Some((flag, value)) => (&option[..LONG_OPTION.len() + flag.len()], Some(value)),
                None => (option, None),
            };
            if HYPERFINE_LONG_CODE.contains(&flag) {
                match attached {
                    Some(attached) => code.push(Some(Cow::Borrowed(attached))),
                    None => {
                        code.push(value());
                        index += 1;
                    }
                }
            } else if let Some(&(_, taken)) = HYPERFINE_LONG_VALUED
                .iter()
                .find(|(valued, _)| *valued == flag)
            {
                index += taken - usize::from(attached.is_some());
            }
            continue;
        }
        for (offset, letter) in option.char_indices().skip(1) {
            let attached = &option[offset + letter.len_utf8()..];
            if HYPERFINE_CODE.contains(letter) {
                if attached.is_empty() {
                    code.push(value());
                    index += 1;
                } else {
                    code.push(Some(Cow::Borrowed(attached)));
                }
                break;
            }
            if let Some(&(_, taken)) = HYPERFINE_VALUED
                .iter()
                .find(|(valued, _)| *valued == letter)
            {
                index += taken - usize::from(!attached.is_empty());
                break;
            }
        }
    }
    code
}

/// The command string `entr -s` runs: its first operand.
fn entr_code<'a>(words: Words<'_, 'a>) -> Vec<Option<Cow<'a, str>>> {
    let mut shell = false;
    let mut index = 1;
    while let Some(&word) = words.get(index) {
        step();
        let Some(word) = word else {
            return vec![None];
        };
        index += 1;
        if word == END_OF_OPTIONS {
            break;
        }
        match word
            .strip_prefix(OPTION)
            .filter(|letters| !letters.is_empty())
        {
            Some(letters) => shell |= letters.contains(ENTR_SHELL),
            None => {
                index -= 1;
                break;
            }
        }
    }
    match words.get(index) {
        Some(&code) if shell => vec![code.map(Cow::Borrowed)],
        _ => Vec::new(),
    }
}

/// What the words before a `ShellStarter`'s command say: whether an option
/// that starts a shell came first, where the command starts, `None` when no
/// word names one, and the value of each option that takes a command line,
/// `None` for one that does not decode.
struct Started<'a> {
    shell: bool,
    command: Option<usize>,
    command_lines: Vec<Option<&'a str>>,
}

impl ShellStarter {
    fn find(name: &str) -> Option<&'static Self> {
        SHELL_STARTERS.iter().find(|starter| starter.name == name)
    }

    /// Reads its options and operands among `words`, or `None` when a word
    /// before the command does not decode, which may be any of them. An
    /// option it does not know takes no value.
    fn scan<'a>(&self, words: Words<'_, 'a>) -> Option<Started<'a>> {
        let mut started = Started {
            shell: false,
            command: None,
            command_lines: Vec::new(),
        };
        let mut operands = 0;
        let mut options = true;
        let mut index = 1;
        while let Some(&word) = words.get(index) {
            step();
            let word = word?;
            index += 1;
            if options && word == END_OF_OPTIONS {
                options = false;
                continue;
            }
            let Some(rest) = word
                .strip_prefix(OPTION)
                .filter(|rest| options && !rest.is_empty())
            else {
                if operands == self.operands {
                    started.command = Some(index - 1);
                    return Some(started);
                }
                operands += 1;
                continue;
            };
            let next = |index: usize| words.get(index).copied().flatten();
            if let Some(long) = rest.strip_prefix(OPTION) {
                let (flag, attached) = match long.split_once(OPTION_VALUE) {
                    Some((flag, value)) => (&word[..LONG_OPTION.len() + flag.len()], Some(value)),
                    None => (word, None),
                };
                started.shell |= self.long_shell.contains(&flag);
                let takes_next = attached.is_none() && self.long_valued.contains(&flag);
                if self.long_command_lines.contains(&flag) {
                    started.command_lines.push(attached.or_else(|| next(index)));
                }
                index += usize::from(takes_next);
                continue;
            }
            for (offset, letter) in rest.char_indices() {
                started.shell |= self.shell.contains(letter);
                if self.valued.contains(letter) {
                    let attached = &rest[offset + letter.len_utf8()..];
                    if self.command_lines.contains(letter) {
                        started.command_lines.push(if attached.is_empty() {
                            next(index)
                        } else {
                            Some(attached)
                        });
                    }
                    index += usize::from(attached.is_empty());
                    break;
                }
            }
        }
        Some(started)
    }
}

/// Whether some words may make the program `name` read the commands it runs
/// from its stdin.
pub fn may_read_commands(name: &str) -> bool {
    [SG, TOOLBOX, PARALLEL].contains(&name) || ShellStarter::find(name).is_some()
}

/// Whether the program `name`, started by `words`, reads the commands it
/// runs from its stdin: a shell it starts when no word names a command or
/// hands it code, `toolbox enter`, `sg` given no command, or `parallel`
/// given neither a command nor arguments. A word that does not decode before
/// the command may make it.
pub fn reads_commands(name: &str, words: Words<'_, '_>) -> bool {
    match name {
        SG => return sg_command(words).is_some_and(|start| words.get(start).is_none()),
        TOOLBOX => {
            return words
                .iter()
                .skip(1)
                .find(|word| !word.is_some_and(|word| word.starts_with(OPTION)))
                == Some(&Some(TOOLBOX_ENTER));
        }
        PARALLEL => return parallel(words).reads_stdin,
        _ => {}
    }
    if let Some((_, letters, long)) = CODE_FLAGS.iter().find(|(program, ..)| *program == name)
        && !code_flags(words, letters, long, "").is_empty()
    {
        return false;
    }
    ShellStarter::find(name).is_some_and(|starter| {
        starter.scan(words).is_none_or(|started| {
            started.command.is_none()
                && (started.shell || starter.shell.is_empty() && starter.long_shell.is_empty())
        })
    })
}

/// The code a `ShellStarter` runs: its command, when an option makes a shell
/// run it, and each command line a unit property it is given starts.
fn started_code<'a>(starter: &ShellStarter, words: Words<'_, 'a>) -> Vec<Option<Cow<'a, str>>> {
    let Some(started) = starter.scan(words) else {
        return vec![None];
    };
    let mut code: Vec<_> = started
        .command_lines
        .iter()
        .filter_map(|line| match line {
            Some(line) => exec_command_line(line).map(|line| Some(Cow::Borrowed(line))),
            None => Some(None),
        })
        .collect();
    if started.shell
        && let Some(start) = started.command
    {
        code.push(joined(&words[start..]));
    }
    code
}

/// The command line a systemd unit property sets, when its key is one whose
/// value is a command line.
fn exec_command_line(property: &str) -> Option<&str> {
    let (key, value) = property.split_once(OPTION_VALUE)?;
    key.starts_with(EXEC_PROPERTY)
        .then(|| value.trim_start_matches(EXEC_PREFIXES))
}

/// What GNU `parallel` runs: each command it builds, and whether it reads
/// the commands from stdin.
struct Parallel<'a> {
    code: Vec<Option<Cow<'a, str>>>,
    reads_stdin: bool,
}

/// Reads `parallel`'s words. An option it does not know takes no value.
fn parallel<'a>(words: Words<'_, 'a>) -> Parallel<'a> {
    let mut parallel = Parallel {
        code: Vec::new(),
        reads_stdin: false,
    };
    let mut replacement = None;
    let mut redefined = false;
    let mut arguments = false;
    let mut pipes = false;
    let mut index = 1;
    while let Some(&word) = words.get(index) {
        step();
        let Some(word) = word else {
            parallel.code.push(None);
            return parallel;
        };
        if word == END_OF_OPTIONS {
            index += 1;
            break;
        }
        let Some(rest) = word.strip_prefix(OPTION).filter(|rest| !rest.is_empty()) else {
            break;
        };
        index += 1;
        let next = words.get(index).copied().flatten();
        if let Some(long) = rest.strip_prefix(OPTION) {
            let (flag, attached) = match long.split_once(OPTION_VALUE) {
                Some((flag, value)) => (&word[..LONG_OPTION.len() + flag.len()], Some(value)),
                None => (word, None),
            };
            let value = attached.or(next);
            if PARALLEL_LONG_CODE.contains(&flag) {
                parallel.code.push(value.map(Cow::Borrowed));
            }
            redefined |= PARALLEL_LONG_REDEFINING.contains(&flag);
            arguments |= flag == PARALLEL_LONG_ARGUMENT_FILE;
            pipes |= PARALLEL_LONG_PIPES.contains(&flag);
            if flag == PARALLEL_LONG_REPLACE {
                replacement = Some(attached.unwrap_or(XARGS_DEFAULT_REPLACE));
            }
            index += usize::from(attached.is_none() && PARALLEL_LONG_VALUED.contains(&flag));
            continue;
        }
        for (offset, letter) in rest.char_indices() {
            let attached = &rest[offset + letter.len_utf8()..];
            if letter == PARALLEL_OPTIONAL_REPLACE {
                replacement = Some(if attached.is_empty() {
                    XARGS_DEFAULT_REPLACE
                } else {
                    attached
                });
                break;
            }
            if PARALLEL_VALUED.contains(letter) {
                arguments |= letter == PARALLEL_ARGUMENT_FILE;
                if letter == PARALLEL_REPLACE {
                    replacement = if attached.is_empty() {
                        next
                    } else {
                        Some(attached)
                    };
                    redefined |= replacement.is_none();
                }
                index += usize::from(attached.is_empty());
                break;
            }
        }
    }
    let rest = words.get(index..).unwrap_or_default();
    let command_end = rest
        .iter()
        .position(|word| word.is_some_and(parallel_separator))
        .unwrap_or(rest.len());
    let command = &rest[..command_end];
    if !command.is_empty() {
        parallel.code.push(if redefined {
            None
        } else {
            joined(command).and_then(|template| filled_template(&template, replacement))
        });
    }
    let mut files = false;
    for &word in &rest[command_end..] {
        step();
        if let Some(separator) = word.filter(|word| parallel_separator(word)) {
            arguments = true;
            files = PARALLEL_FILES.contains(&separator);
            if files && command.is_empty() {
                parallel.code.push(None);
            }
        } else if command.is_empty() && !files {
            parallel.code.push(word.map(Cow::Borrowed));
        }
    }
    parallel.reads_stdin = command.is_empty() && !arguments && !pipes;
    parallel
}

/// Whether `word` ends `parallel`'s command, starting the arguments after it
/// or the files that list them.
pub fn parallel_separator(word: &str) -> bool {
    PARALLEL_ARGUMENTS.contains(&word) || PARALLEL_FILES.contains(&word)
}

/// A `parallel` command template with each replacement string in it, a
/// brace pair without spaces or `replacement`, in place of a word that does
/// not decode, or that word after it when it holds none. `None` when a
/// replacement string stands inside single quotes, where no shell word
/// stands for it, or one is Perl code.
fn filled_template(template: &str, replacement: Option<&str>) -> Option<Cow<'static, str>> {
    if template.contains(PERL_REPLACEMENT)
        || replacement.is_some_and(|replacement| replacement.len() > MAX_REPLACEMENT_CHARS)
    {
        return None;
    }
    let replacement = replacement.filter(|replacement| !replacement.is_empty());
    let mut filled = String::with_capacity(template.len());
    let mut quoted = false;
    let mut replaced = false;
    let mut rest = template;
    while let Some(character) = rest.chars().next() {
        step();
        let length = replacement
            .filter(|replacement| rest.starts_with(replacement))
            .map(str::len)
            .or_else(|| {
                (character == REPLACEMENT_OPEN)
                    .then(|| {
                        rest.char_indices()
                            .skip(1)
                            .take(MAX_REPLACEMENT_CHARS)
                            .find(|&(_, inner)| {
                                inner == REPLACEMENT_OPEN
                                    || inner == REPLACEMENT_CLOSE
                                    || inner.is_whitespace()
                            })
                    })
                    .flatten()
                    .filter(|&(_, inner)| inner == REPLACEMENT_CLOSE)
                    .map(|(close, _)| close + REPLACEMENT_CLOSE.len_utf8())
            });
        if let Some(length) = length {
            if quoted {
                return None;
            }
            filled.push_str(PARALLEL_ARGUMENT);
            replaced = true;
            rest = &rest[length..];
            continue;
        }
        quoted ^= character == SINGLE_QUOTE;
        filled.push(character);
        rest = &rest[character.len_utf8()..];
    }
    if !replaced {
        filled.push_str(CODE_SEPARATOR);
        filled.push_str(PARALLEL_ARGUMENT);
    }
    Some(Cow::Owned(filled))
}

/// The command an `ssh` configuration line names, when its key is one whose
/// value is a command.
fn configured_command(line: &str) -> Option<&str> {
    let (key, value) =
        line.split_once(|character: char| character == OPTION_VALUE || character.is_whitespace())?;
    SSH_COMMAND_KEYS
        .iter()
        .any(|command| command.eq_ignore_ascii_case(key))
        .then(|| {
            value.trim_start_matches(|character: char| {
                character == OPTION_VALUE || character.is_whitespace()
            })
        })
}

/// Where the command string `watch` hands its shell starts, or `None` when
/// an option makes it run its words as a command.
fn watch_command(words: Words<'_, '_>) -> Option<usize> {
    let mut index = 1;
    while let Some(Some(word)) = words.get(index).copied() {
        if word == END_OF_OPTIONS {
            return Some(index + 1);
        }
        if word.len() == 1 || !word.starts_with(OPTION) {
            break;
        }
        index += 1;
        if let Some(long) = word.strip_prefix(LONG_OPTION) {
            if word == WATCH_LONG_EXEC {
                return None;
            }
            if !long.contains(OPTION_VALUE) && WATCH_LONG_VALUED.contains(&word) {
                index += 1;
            }
            continue;
        }
        for (offset, letter) in word.char_indices().skip(1) {
            if letter == WATCH_EXEC {
                return None;
            }
            if WATCH_VALUED.contains(letter) {
                index += usize::from(offset + letter.len_utf8() == word.len());
                break;
            }
        }
    }
    Some(index)
}

/// Words joined as a shell joins them for `eval` or `sh -c`, or `None` when
/// one does not decode.
fn joined<'a>(words: &[Option<&'a str>]) -> Option<Cow<'a, str>> {
    match words {
        [word] => word.map(Cow::Borrowed),
        _ => words
            .iter()
            .copied()
            .collect::<Option<Vec<_>>>()
            .map(|words| Cow::Owned(words.join(CODE_SEPARATOR))),
    }
}

/// Whether a flag of the program `name` may run a command with each file it
/// finds in place of a placeholder.
pub fn fills_placeholders(name: &str) -> bool {
    PLACEHOLDER_FILLERS.contains(&name)
}

/// Whether `xargs` or a flag that runs a command for each file it finds puts
/// that file in place of part of `word`.
pub fn holds_placeholder(word: &str) -> bool {
    PLACEHOLDERS
        .iter()
        .any(|placeholder| word.contains(placeholder))
}

/// Where `xargs` puts the words it reads from its input in the command it
/// runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XargsInput<'a> {
    /// After the command's own words.
    Appended,
    /// In place of this text in each word, `None` when it does not decode.
    Replaces(Option<&'a str>),
}

/// How `xargs`, when `name` is it, places its input in the command it runs,
/// from the options before that command.
pub fn xargs_input<'a>(name: &str, options: &[Option<&'a str>]) -> Option<XargsInput<'a>> {
    let xargs = runner(name).filter(|runner| runner.name == XARGS)?;
    let mut replacement = None;
    let mut words = options.iter().copied();
    while let Some(word) = words.next() {
        let Some(word) = word else { continue };
        if let Some(long) = word.strip_prefix(XARGS_LONG_REPLACE) {
            if long.is_empty() || long.starts_with(OPTION_VALUE) {
                replacement = Some(Some(
                    long.strip_prefix(OPTION_VALUE)
                        .unwrap_or(XARGS_DEFAULT_REPLACE),
                ));
            }
            continue;
        }
        if word.starts_with(LONG_OPTION) {
            continue;
        }
        let Some(cluster) = word.strip_prefix(OPTION) else {
            continue;
        };
        for (offset, letter) in cluster.char_indices() {
            let rest = &cluster[offset + letter.len_utf8()..];
            if letter == XARGS_REPLACE {
                replacement = Some(if rest.is_empty() {
                    words.next().flatten()
                } else {
                    Some(rest)
                });
                break;
            }
            if letter == XARGS_OPTIONAL_REPLACE {
                replacement = Some(Some(if rest.is_empty() {
                    XARGS_DEFAULT_REPLACE
                } else {
                    rest
                }));
                break;
            }
            if xargs.optional.contains(letter) {
                break;
            }
            if xargs.valued.contains(letter) {
                if rest.is_empty() {
                    words.next();
                }
                break;
            }
        }
    }
    Some(replacement.map_or(XargsInput::Appended, XargsInput::Replaces))
}

/// One of git's global options: the flag, whether its value is attached with
/// `=`, and its value, `Some(None)` when that does not decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitGlobal<'a> {
    pub flag: &'a str,
    pub value: Option<Option<&'a str>>,
    attached: bool,
}

impl GitGlobal<'_> {
    fn words(&self) -> usize {
        if self.value.is_some() && !self.attached {
            2
        } else {
            1
        }
    }
}

/// Splits git's global options from its subcommand: the options before it,
/// and how many words they take. It stops at the first word that is no global
/// option git knows, or that does not decode. A value that does not decode
/// still belongs to its option.
pub fn git_globals<'a>(arguments: &[Option<&'a str>]) -> (Vec<GitGlobal<'a>>, usize) {
    let mut globals = Vec::new();
    let mut index = 0;
    while let Some(Some(word)) = arguments.get(index).copied() {
        step();
        let global = if GIT_SWITCHES.contains(&word) {
            GitGlobal {
                flag: word,
                value: None,
                attached: false,
            }
        } else if let Some((flag, value)) = word
            .split_once(OPTION_VALUE)
            .filter(|(flag, _)| GIT_LONG_VALUED.contains(flag))
        {
            GitGlobal {
                flag,
                value: Some(Some(value)),
                attached: true,
            }
        } else if GIT_SHORT_VALUED.contains(&word) || GIT_LONG_VALUED.contains(&word) {
            let Some(&value) = arguments.get(index + 1) else {
                break;
            };
            GitGlobal {
                flag: word,
                value: Some(value),
                attached: false,
            }
        } else {
            break;
        };
        index += global.words();
        globals.push(global);
    }
    (globals, index)
}

/// Whether any argument is one of the `denied` flags: the flag itself, with a
/// value attached by `=`, a long flag cut short as GNU tools accept, or a
/// one-letter flag inside a cluster.
pub fn denies(arguments: &[&str], denied: &[&str]) -> bool {
    arguments
        .iter()
        .any(|argument| names_flag(argument, denied, ""))
}

/// Whether one argument is one of `flags`, as `denies` reads it, where a
/// letter of `valued` in a cluster takes the rest of it as its value.
fn names_flag(argument: &str, flags: &[&str], valued: &str) -> bool {
    flags.iter().any(|flag| {
        argument == *flag
            || argument
                .strip_prefix(flag)
                .is_some_and(|rest| rest.starts_with(OPTION_VALUE))
            || (argument.starts_with(LONG_OPTION)
                && argument.len() > LONG_OPTION.len()
                && flag.starts_with(argument.split(OPTION_VALUE).next().unwrap_or(argument)))
            || cluster_holds(argument, flag, valued)
    })
}

/// A one-letter flag can travel inside a cluster, where `rg -iz` is `rg -i -z`.
/// Matching whole words would read the cluster as a word of its own and miss it.
///
/// A cluster is only a cluster for a single-letter flag, so no long flag is
/// tested this way, and a pattern that happens to carry the letter costs a
/// prompt rather than an allowance.
pub fn hides_in_cluster(argument: &str, flag: &str) -> bool {
    cluster_holds(argument, flag, "")
}

/// `hides_in_cluster`, where a letter of `valued` takes the rest of the
/// cluster as its value, so `fd -tx` names a type and runs nothing.
fn cluster_holds(argument: &str, flag: &str, valued: &str) -> bool {
    let mut letters = flag.strip_prefix(OPTION).into_iter().flat_map(str::chars);
    let (Some(letter), None) = (letters.next(), letters.next()) else {
        return false;
    };
    argument
        .strip_prefix(OPTION)
        .filter(|cluster| !cluster.starts_with(OPTION))
        .is_some_and(|cluster| {
            cluster
                .chars()
                .take_while(|&character| character == letter || !valued.contains(character))
                .any(|character| character == letter)
        })
}

/// `command -v|-V NAME…` and `type [-afptP] NAME…` only report what each name
/// resolves to.
pub fn name_lookup(executable: &str, arguments: &[&str]) -> bool {
    let names = match executable {
        LOOKUP_COMMAND => match arguments {
            [flag, names @ ..] if LOOKUP_FLAGS.contains(flag) => names,
            _ => return false,
        },
        LOOKUP_TYPE => {
            let flags = arguments
                .iter()
                .take_while(|argument| {
                    argument.strip_prefix(OPTION).is_some_and(|flags| {
                        !flags.is_empty() && flags.chars().all(|flag| TYPE_FLAGS.contains(flag))
                    })
                })
                .count();
            &arguments[flags..]
        }
        _ => return false,
    };
    !names.is_empty()
        && names
            .iter()
            .all(|name| !name.is_empty() && !name.starts_with(OPTION))
}

/// `name_lookup` for words that may not decode, which never only look up. It
/// reads past the first argument only when that could start a lookup, so a
/// chain of `command` costs its length.
pub fn looks_up_names(executable: &str, arguments: &[Option<&str>]) -> bool {
    let lookup = match executable {
        LOOKUP_COMMAND => arguments
            .first()
            .copied()
            .flatten()
            .is_some_and(|flag| LOOKUP_FLAGS.contains(&flag)),
        LOOKUP_TYPE => true,
        _ => false,
    };
    lookup
        && arguments
            .iter()
            .copied()
            .inspect(|_| step())
            .collect::<Option<Vec<_>>>()
            .is_some_and(|arguments| name_lookup(executable, &arguments))
}

#[cfg(debug_assertions)]
thread_local! {
    static STEPS: Cell<usize> = const { Cell::new(0) };
}

/// Counts one step over a word of a line, or one parse of shell code, so a
/// test can bound the work a line costs without timing it.
pub fn step() {
    #[cfg(debug_assertions)]
    STEPS.with(|steps| steps.set(steps.get() + 1));
}

/// How many steps `run` takes.
#[cfg(debug_assertions)]
pub fn steps_of(run: impl FnOnce()) -> usize {
    STEPS.with(|steps| steps.set(0));
    run();
    STEPS.with(Cell::get)
}

fn decimal(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// `NAME=VALUE` before the command `env` runs.
fn assignment(word: &str) -> bool {
    word.split_once(ASSIGNMENT).is_some_and(|(name, _)| {
        let mut characters = name.chars();
        characters
            .next()
            .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
            && characters.all(|character| character == '_' || character.is_ascii_alphanumeric())
    })
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        Inner, Platform, Words, command_flag, git_globals, handed_code, reads_commands,
        restrained_name, runner, runs_given_code, versioned_interpreter,
    };

    /// Stands for a word that does not decode and may become any number of words.
    const SPREAD: &str = "?";
    /// Stands for one word that does not decode.
    const UNKNOWN: &str = "!";

    fn words(command: &str) -> Vec<Option<&str>> {
        command
            .split(' ')
            .map(|word| (word != SPREAD && word != UNKNOWN).then_some(word))
            .collect()
    }

    fn spreads(command: &str) -> Vec<bool> {
        command.split(' ').map(|word| word == SPREAD).collect()
    }

    #[test_case("python", Some("python"); "bare")]
    #[test_case("python3", Some("python"); "major")]
    #[test_case("python3.12", Some("python"); "minor")]
    #[test_case("python3x", None; "a suffix that is not a version")]
    #[test_case("pythonista", None; "a longer name")]
    #[test_case("rustfmt", None; "not an interpreter")]
    fn versioned_interpreter_reads_only_version_suffixes(name: &str, expected: Option<&str>) {
        assert_eq!(versioned_interpreter(name), expected);
    }

    #[test_case("sudo", true; "privileged")]
    #[test_case("runuser", true; "privileged by another name")]
    #[test_case("source", true; "indirect")]
    #[test_case("bash", true; "parsed shell")]
    #[test_case("xargs", true; "wrapper")]
    #[test_case("timeout", true; "transparent runner")]
    #[test_case("watch", true; "opaque runner")]
    #[test_case("sed", true; "payload")]
    #[test_case("mksh", true; "another shell")]
    #[test_case("node22", true; "versioned interpreter")]
    #[test_case("rustfmt", false; "formatter")]
    #[test_case("git", false; "version control")]
    fn runs_given_code_names_every_code_runner(name: &str, expected: bool) {
        assert_eq!(runs_given_code(name), expected);
    }

    #[test_case("timeout 60 cargo test", Inner::At(2); "a_duration")]
    #[test_case("timeout -s KILL 60 cargo test", Inner::At(4); "a_separate_value")]
    #[test_case("timeout -sKILL -k5 60 cargo test", Inner::At(4); "attached_values")]
    #[test_case("timeout --signal=KILL 60 cargo test", Inner::At(3); "a_long_value")]
    #[test_case("timeout -v --foreground 60 cargo test", Inner::At(4); "switches")]
    #[test_case("timeout -- 60 cargo test", Inner::At(3); "the_end_of_options")]
    #[test_case("timeout 60", Inner::Absent; "no_command")]
    #[test_case("timeout --sig=KILL 60 cargo", Inner::Unknown; "an_abbreviation")]
    #[test_case("timeout -q 60 cargo", Inner::Unknown; "an_unknown_flag")]
    #[test_case("nohup rm -rf x", Inner::At(1); "nohup")]
    #[test_case("nice -5 make", Inner::At(2); "an_old_style_adjustment")]
    #[test_case("nice -n 5 make", Inner::At(3); "an_adjustment")]
    #[test_case("nice", Inner::Absent; "nice_alone")]
    #[test_case("stdbuf -oL make", Inner::At(2); "stdbuf")]
    #[test_case("flock /tmp/lock make", Inner::At(2); "a_lock_file")]
    #[test_case("flock -n -w 5 /tmp/lock make", Inner::At(5); "lock_options")]
    #[test_case("flock /tmp/lock -c make", Inner::Code(2); "a_shell_string_after_the_file")]
    #[test_case("flock -c make /tmp/lock", Inner::Code(1); "a_shell_string_flag")]
    #[test_case("flock 9", Inner::Absent; "a_descriptor")]
    #[test_case("ionice -c3 make", Inner::At(2); "an_io_class")]
    #[test_case("ionice -p 1", Inner::Unknown; "a_process")]
    #[test_case("chrt -o 0 make", Inner::At(3); "a_priority")]
    #[test_case("taskset -c 0 make", Inner::At(3); "a_cpu_list")]
    #[test_case("env -i FOO=1 git push", Inner::At(3); "an_environment")]
    #[test_case("env -S 'git push'", Inner::Code(1); "a_split_string")]
    #[test_case("xargs -n1 -I {} git push", Inner::At(4); "xargs")]
    #[test_case("env - git push", Inner::At(2); "env_with_a_lone_dash")]
    #[test_case("xargs --max-lines git status", Inner::At(2); "an_optional_long_value_left_out")]
    #[test_case("xargs --max-lines=2 git status", Inner::At(2); "an_optional_long_value")]
    #[test_case("xargs -l git status", Inner::At(2); "an_optional_letter_value_left_out")]
    #[test_case("xargs -l2 git status", Inner::At(2); "an_optional_letter_value")]
    #[test_case("xargs -i git status", Inner::At(2); "an_optional_replacement_left_out")]
    #[test_case("xargs --replace=X git status", Inner::At(2); "an_optional_replacement")]
    #[test_case("xargs -e git status", Inner::At(2); "an_optional_end_of_file_left_out")]
    #[test_case("xargs --eof=x git status", Inner::At(2); "an_optional_end_of_file")]
    #[test_case("eatmydata make", Inner::At(1); "eatmydata")]
    #[test_case("xvfb-run -a -s -ac make", Inner::At(4); "xvfb_run")]
    #[test_case("timeout ! cargo test", Inner::Operand { at: 2, from: 1 }; "a_duration_built_at_run_time")]
    #[test_case("timeout ? cargo test", Inner::Spread(1); "a_duration_that_may_split")]
    #[test_case("nice -n ! cargo test", Inner::At(3); "a_value_built_at_run_time")]
    #[test_case("nice -n ? cargo test", Inner::Spread(2); "a_value_that_may_split")]
    #[test_case("timeout ! 60 cargo", Inner::Operand { at: 2, from: 1 }; "an_operand_built_at_run_time")]
    #[test_case("timeout -k ! ! cargo", Inner::Operand { at: 4, from: 3 }; "a_value_and_an_operand_built_at_run_time")]
    #[test_case("exec -a name git push", Inner::At(3); "exec_with_a_name")]
    #[test_case("nice ! cargo", Inner::Undecoded(1); "an_option_that_does_not_decode")]
    #[test_case("timeout 60 !", Inner::Undecoded(2); "a_command_that_does_not_decode")]
    fn a_runner_finds_the_command_it_runs(command: &str, expected: Inner) {
        let (texts, spreads) = (words(command), spreads(command));
        let runner = runner(texts[0].unwrap()).unwrap();
        assert_eq!(runner.inner(Words::new(&texts, &spreads)), expected);
    }

    #[test]
    fn words_alone_may_each_become_any_number() {
        let texts = words("nice -n ! cargo");
        assert_eq!(
            runner("nice").unwrap().inner(Words::from(&texts[..])),
            Inner::Spread(2)
        );
    }

    #[test_case("ssh host git push", &[Some("git push")]; "a_remote_command")]
    #[test_case("ssh -p 22 -t host 'git push'", &[Some("'git push'")]; "a_remote_command_past_options")]
    #[test_case("ssh host", &[]; "a_login")]
    #[test_case("ssh -o ProxyCommand=nc host", &[Some("nc")]; "a_proxy_command")]
    #[test_case("ssh -oproxycommand=nc host", &[Some("nc")]; "an_attached_proxy_command")]
    #[test_case("ssh -o Port=22 host", &[]; "another_configuration")]
    #[test_case("ssh ! host x", &[None]; "an_option_that_does_not_decode")]
    #[test_case("su -c x root", &[Some("x")]; "su_code")]
    #[test_case("su root -- -c x", &[Some("x")]; "su_code_past_the_end_of_options")]
    #[test_case("watch -n 1 git status", &[Some("git status")]; "a_watched_command")]
    #[test_case("watch -x git status", &[]; "a_watched_command_run_as_words")]
    #[test_case("eval git push", &[Some("git push")]; "eval")]
    #[test_case("eval git !", &[None]; "eval_of_a_word_that_does_not_decode")]
    #[test_case("flock lk -c x", &[Some("x")]; "a_runner_shell_flag")]
    #[test_case("rsync -e 'ssh -i k' a b", &[Some("'ssh")]; "a_remote_shell_flag")]
    #[test_case("ssh host -o ProxyCommand=nc", &[Some("nc")]; "an_ssh_option_after_the_destination")]
    #[test_case("ssh host -p 2222 x", &[Some("x")]; "an_ssh_value_after_the_destination")]
    #[test_case("ssh host -t x", &[Some("x")]; "an_ssh_switch_after_the_destination")]
    #[test_case("ssh -- host -t x", &[Some("-t x")]; "ssh_past_the_end_of_options")]
    #[test_case("eval -- git push", &[Some("git push")]; "eval_past_the_end_of_options")]
    #[test_case("sg docker x", &[Some("x")]; "sg")]
    #[test_case("sg docker -c x", &[Some("x")]; "sg_with_c")]
    #[test_case("sg - docker x", &[Some("x")]; "sg_with_a_login_environment")]
    #[test_case("sg docker", &[]; "sg_without_a_command")]
    #[test_case("hyperfine x y", &[Some("x"), Some("y")]; "hyperfine_commands")]
    #[test_case("hyperfine -p x -r 3 y", &[Some("x"), Some("y")]; "hyperfine_prepare")]
    #[test_case("hyperfine --prepare=x y", &[Some("x"), Some("y")]; "hyperfine_attached_prepare")]
    #[test_case("hyperfine --setup x --conclude y -c z w", &[Some("x"), Some("y"), Some("z"), Some("w")]; "hyperfine_setup_conclude_and_cleanup")]
    #[test_case("hyperfine -L v a,b x", &[Some("x")]; "hyperfine_parameter_list")]
    #[test_case("hyperfine -P n 1 3 x", &[Some("x")]; "hyperfine_parameter_scan")]
    #[test_case("hyperfine -n name x", &[Some("x")]; "hyperfine_command_name")]
    #[test_case("entr -s x", &[Some("x")]; "entr_shell")]
    #[test_case("entr -cs x y", &[Some("x")]; "entr_clustered_shell")]
    #[test_case("entr x y", &[]; "entr_words")]
    #[test_case("su --session-command x root", &[Some("x")]; "su_session_command")]
    #[test_case("runuser --session-command=x root", &[Some("x")]; "runuser_session_command")]
    #[test_case("trap x EXIT", &[Some("x")]; "trap")]
    #[test_case("trap -- x INT", &[Some("x")]; "trap_past_the_end_of_options")]
    #[test_case("trap - INT", &[]; "trap_reset")]
    #[test_case("trap INT", &[]; "trap_reset_of_one_signal")]
    #[test_case("trap -p", &[]; "trap_print")]
    #[test_case("sudo -s x y", &[Some("x y")]; "sudo_shell")]
    #[test_case("sudo -u me -i x", &[Some("x")]; "sudo_login_shell_after_a_user")]
    #[test_case("sudo --user=me --shell x", &[Some("x")]; "sudo_long_shell")]
    #[test_case("sudo -u -s x", &[]; "sudo_user_named_like_an_option")]
    #[test_case("sudo x -s", &[]; "sudo_command_with_an_option")]
    #[test_case("systemd-run -p ExecStartPre=-x true", &[Some("x")]; "systemd_exec_property")]
    #[test_case("systemd-run --property=ExecStart=x", &[Some("x")]; "systemd_long_exec_property")]
    #[test_case("systemd-run -p MemoryMax=1G x", &[]; "systemd_other_property")]
    #[test_case("parallel x ::: a", &[Some("x \"$1\"")]; "parallel_appends_its_argument")]
    #[test_case("parallel x{} ::: a", &[Some("x\"$1\"")]; "parallel_replacement_string")]
    #[test_case("parallel -I@ x@ ::: a", &[Some("x\"$1\"")]; "parallel_named_replacement_string")]
    #[test_case("parallel x'{}' ::: a", &[None]; "parallel_quoted_replacement_string")]
    #[test_case("parallel x{=s/a/b/=} ::: a", &[None]; "parallel_perl_replacement_string")]
    #[test_case("parallel --rpl {X} x{X} ::: a", &[None]; "parallel_redefined_replacement_string")]
    #[test_case("parallel -j 4 ::: x y", &[Some("x"), Some("y")]; "parallel_arguments_as_commands")]
    #[test_case("parallel :::: list", &[None]; "parallel_commands_from_a_file")]
    #[test_case("parallel --ssh x -S h y ::: a", &[Some("x"), Some("y \"$1\"")]; "parallel_ssh_command")]
    fn handed_code_is_every_piece_of_code_a_program_runs(command: &str, expected: &[Option<&str>]) {
        let texts = words(command);
        let name = texts[0].unwrap();
        let code = handed_code(name, Words::from(&texts[..]));
        assert_eq!(
            code.iter().map(|code| code.as_deref()).collect::<Vec<_>>(),
            expected
        );
    }

    #[test_case("su root", true; "su")]
    #[test_case("su -c x root", false; "su_with_code")]
    #[test_case("su root x", false; "su_running_a_script")]
    #[test_case("sudo -s", true; "sudo_shell")]
    #[test_case("sudo -u me -i", true; "sudo_login_shell_after_a_user")]
    #[test_case("sudo -s x", false; "sudo_shell_with_a_command")]
    #[test_case("sudo tee x", false; "sudo_command")]
    #[test_case("sudo", false; "sudo_alone")]
    #[test_case("chroot /", true; "chroot")]
    #[test_case("chroot / x", false; "chroot_command")]
    #[test_case("nsenter -t 1 -m", true; "nsenter")]
    #[test_case("nsenter -t 1 -m x", false; "nsenter_command")]
    #[test_case("script -q /dev/null", true; "script")]
    #[test_case("script -qc x /dev/null", false; "script_with_code")]
    #[test_case("sg docker", true; "sg")]
    #[test_case("sg docker x", false; "sg_command")]
    #[test_case("toolbox enter", true; "toolbox_enter")]
    #[test_case("toolbox run x", false; "toolbox_run")]
    #[test_case("systemd-run -S", true; "systemd_shell")]
    #[test_case("systemd-run -u x y", false; "systemd_command")]
    #[test_case("parallel -j 4", true; "parallel_without_a_command")]
    #[test_case("parallel x", false; "parallel_reading_arguments")]
    #[test_case("parallel ::: x", false; "parallel_given_arguments")]
    #[test_case("parallel -a list", false; "parallel_reading_an_argument_file")]
    #[test_case("parallel --pipe", false; "parallel_piping")]
    #[test_case("tee x", false; "another_program")]
    fn reads_commands_finds_a_shell_reading_stdin(command: &str, expected: bool) {
        let texts = words(command);
        assert_eq!(
            reads_commands(texts[0].unwrap(), Words::from(&texts[..])),
            expected
        );
    }

    #[test_case("find", ". -name x", None; "a_search")]
    #[test_case("find", ". -exec rm -rf {} ;", Some(1); "an_exec")]
    #[test_case("find", "/ -delete", Some(1); "a_delete")]
    #[test_case("rg", "--pre rm x .", Some(0); "a_preprocessor")]
    #[test_case("rg", "--pre=rm x", Some(0); "an_attached_preprocessor")]
    #[test_case("rg", "--pretty x", None; "a_longer_flag")]
    #[test_case("fd", ". -X rm", Some(1); "a_batch_exec")]
    #[test_case("fd", "-Hx rm", Some(0); "a_clustered_exec")]
    #[test_case("sort", "--compress-program=sh x", Some(0); "a_compressor")]
    #[test_case("sort", "--compress-prog=sh x", Some(0); "a_shortened_compressor")]
    #[test_case("tar", "xIf zstd a.tar", Some(0); "an_old_style_cluster")]
    #[test_case("tar", "-xf a.tar", None; "an_extraction")]
    #[test_case("git", "-c core.pager=sh log", Some(0); "a_git_configuration")]
    #[test_case("git", "-C . -c a=b log", Some(2); "a_configuration_after_a_directory")]
    #[test_case("git", "--exec-path", None; "printing_the_exec_path")]
    #[test_case("git", "--exec-path=/tmp log", Some(0); "setting_the_exec_path")]
    #[test_case("git", "log -c", None; "a_combined_diff")]
    #[test_case("fd", "-tx .", None; "an_exec_letter_inside_a_type")]
    #[test_case("tar", "-cfIndex.tar x", None; "a_compressor_letter_inside_a_file_name")]
    #[test_case("tar", "-cIf zstd a.tar", Some(0); "a_compressor_before_the_file")]
    #[test_case("rsync", "-avze ssh a b", Some(0); "a_remote_shell_in_a_cluster")]
    fn a_command_flag_is_found_where_it_runs_something(
        executable: &str,
        arguments: &str,
        expected: Option<usize>,
    ) {
        assert_eq!(command_flag(executable, &words(arguments)), expected);
    }

    #[test_case("-C . push", 2; "a_directory")]
    #[test_case("--no-pager -c a=b push", 3; "a_switch_and_a_value")]
    #[test_case("--git-dir=.git --work-tree . push", 3; "long_values")]
    #[test_case("push -C .", 0; "a_subcommand_first")]
    #[test_case("-C", 0; "a_missing_value")]
    #[test_case("-C ! push", 2; "a_directory_built_at_run_time")]
    #[test_case("-C . -C ? push", 4; "a_second_directory_that_may_split")]
    #[test_case("! push", 0; "an_option_that_does_not_decode")]
    fn git_globals_end_where_the_subcommand_starts(arguments: &str, consumed: usize) {
        assert_eq!(git_globals(&words(arguments)).1, consumed);
    }

    #[test_case("Git", Platform::Unix, "Git"; "kept_where_names_have_case")]
    #[test_case("/usr/bin/git", Platform::Unix, "git"; "a_path")]
    #[test_case("C:\\x\\git.exe", Platform::Unix, "C:\\x\\git.exe"; "a_backslash_off_windows")]
    #[test_case("RM", Platform::MacOs, "rm"; "case_folded")]
    #[test_case("TIMEOUT", Platform::MacOs, "timeout"; "a_runner_folded")]
    #[test_case("git.exe", Platform::Windows, "git"; "an_executable_suffix")]
    #[test_case("GIT.EXE", Platform::Windows, "git"; "a_folded_suffix")]
    #[test_case("C:\\x\\git.exe", Platform::Windows, "git"; "a_windows_path")]
    #[test_case(".exe", Platform::Windows, ".exe"; "a_suffix_alone")]
    #[test_case("git", Platform::MacOs, "git"; "already_folded")]
    #[test_case("Git.exe", Platform::MacOs, "git.exe"; "an_executable_suffix_off_windows")]
    fn executable_names_fold_where_the_platform_ignores_case(
        executable: &str,
        platform: Platform,
        expected: &str,
    ) {
        assert_eq!(restrained_name(executable, platform), expected);
    }
}
