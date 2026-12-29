//! Classifies shell commands that only observe, and finds what they open.
//!
//! The allowlist is deliberately small. Anything it does not recognize is
//! prompted, or refused to an agent that may only read, so the list never has
//! to be exhaustive to be safe.
//!
//! Workcell decodes each word; this module only decides policy over the result.
//! Deciding what a word means from its raw text is what leaked `$HOME`, then a
//! brace expansion, so the decoding is not repeated here.

use std::io::ErrorKind;
use std::iter;
use std::path::{Component, Path, PathBuf};

use caudra_agent::permissions::{
    PermissionManager, PermissionResource, PermissionResourceAccess, PermissionResourceKind,
    ReadRoots, RefusedSetting, ShellOpacity, entered_process,
    executables::{
        command_flag, denies, git_globals, hides_in_cluster, name_lookup, versioned_interpreter,
    },
    filesystem_permission_resource, opened_by_git, sed_only_prints,
};
use caudra_agent::tools::NotRead;
use caudra_storage::paths::canonicalize_clean;
#[cfg(test)]
use workcell::shell::ShellCommandAnalysis;
use workcell::shell::{
    PreparedShell, ShellCommandScope, ShellWord,
    bash::{BashCwdSet, VariableEffect, logical_path, tests_or_prints, variable_effect},
};

use crate::pattern_analysis::{CommandFacts, NULL_DEVICE, ShellFacts, shell_facts};
use crate::shell_glob::expand_glob;

const VERSION_FLAG: &str = "--version";
const VERSION_ONLY: &[&str] = &[VERSION_FLAG];
/// Executables whose version flags only print, keyed by the name
/// `versioned_interpreter` resolves to. A probe is one of these flags and
/// nothing else. `python -v` starts a verbose REPL and `ruby -v` reads a
/// program from stdin, so neither flag is listed.
const VERSION_PROBES: &[(&str, &[&str])] = &[
    ("python", &[VERSION_FLAG, "-V"]),
    ("node", &[VERSION_FLAG, "-v"]),
    ("npm", &[VERSION_FLAG, "-v"]),
    ("pnpm", &[VERSION_FLAG, "-v"]),
    ("yarn", &[VERSION_FLAG, "-v"]),
    ("deno", VERSION_ONLY),
    ("bun", VERSION_ONLY),
    ("cargo", &[VERSION_FLAG, "-V"]),
    ("rustc", &[VERSION_FLAG, "-V"]),
    ("rustup", &[VERSION_FLAG, "-V"]),
    ("go", &["version"]),
    ("java", &["-version", VERSION_FLAG]),
    ("ruby", VERSION_ONLY),
    ("perl", &[VERSION_FLAG, "-v"]),
    ("gcc", VERSION_ONLY),
    ("clang", VERSION_ONLY),
    ("make", VERSION_ONLY),
    ("cmake", VERSION_ONLY),
    (GIT, VERSION_ONLY),
    ("just", VERSION_ONLY),
    (RG, VERSION_ONLY),
    (JQ, VERSION_ONLY),
    ("uv", VERSION_ONLY),
    ("pip", VERSION_ONLY),
    ("pip3", VERSION_ONLY),
    ("nix", VERSION_ONLY),
    ("docker", VERSION_ONLY),
];
const LOOKUP_COMMAND: &str = "command";
const LOOKUP_TYPE: &str = "type";
const GIT: &str = "git";
const GIT_READ_SUBCOMMANDS: &[&str] = &[
    "blame",
    "check-ignore",
    "check-ref-format",
    "describe",
    "diff",
    "for-each-ref",
    "log",
    "ls-files",
    "ls-tree",
    "merge-base",
    "name-rev",
    "rev-list",
    "rev-parse",
    "shortlog",
    "show",
    "show-ref",
    "status",
];
/// `git grep` takes too many flags to list, and only these run anything:
/// `-O` opens a pager on the matches, `--textconv` runs the conversion drivers
/// the repository configures, and `--help` the viewer for manual pages.
const GIT_GREP_DENIED_FLAGS: &[&str] = &["-O", "--open-files-in-pager", "--textconv", "--help"];
const GIT_WORKTREE_LIST_FLAGS: &[&str] = &["--porcelain", "-v", "--verbose", "-z"];
/// `cat-file` reads objects through these alone. `--textconv`, `--filters`, and
/// the batch modes are absent.
const GIT_CAT_FILE_FLAGS: &[&str] = &["-p", "-t", "-s", "-e"];
/// Short flags whose value travels glued to them, as in `-U5`, `-M50%`, and
/// `-Sneedle`.
const GIT_GLUED_FLAGS: &[&str] = &["-U", "-M", "-C", "-B", "-S", "-G", "-n"];
/// Subcommands with a short flag whose value is a file they read, and the
/// letters of their other flags with a value. Git prints lines of either file,
/// in its matches or its errors.
const GIT_FILE_FLAGS: &[(&str, char, &str)] = &[("blame", 'S', "L"), ("grep", 'f', "ABCem")];
/// What the words of `git stash show` may hold beside letters and digits. Git
/// before 2.22 runs it as a shell script that splits its flags at spaces, fills
/// in the names of files for patterns, and hands the other words to `eval`.
const GIT_STASH_SHOW_MARKS: &str = "-_./:=%@{}^~";
/// Where `git remote` finds what it prints. An address can hold a token, also
/// where it is the name of a remote, so reading this file takes an approval.
const GIT_SETTINGS: &str = ".git/config";
const GIT_READ_FLAGS: &[&str] = &[
    "--oneline",
    "--short",
    "--stat",
    "--numstat",
    "--name-only",
    "--name-status",
    "--summary",
    "--check",
    "--cached",
    "--staged",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--color=never",
    "--no-renames",
    "--no-index",
    "--raw",
    "--patch",
    "--quiet",
    "--exit-code",
    "--all",
    "--count",
    "--abbrev-ref",
    "--show-toplevel",
    "--show-prefix",
    "--verify",
    "--porcelain",
    "--porcelain=v1",
    "--porcelain=v2",
    "--graph",
    "--decorate",
    "--no-decorate",
    "--reverse",
    "--first-parent",
    "--no-merges",
    "--merges",
    "--left-right",
    "--cherry-pick",
    "--boundary",
    "--tags",
    "--heads",
    "--remotes",
    "--full-name",
    "--full-tree",
    "--long",
    "--pretty",
    "--abbrev-commit",
    "--no-abbrev-commit",
    "--follow",
    "--shortstat",
    "--no-patch",
    "--word-diff",
    "--find-renames",
    "--find-copies",
    "--ancestry-path",
    "--topo-order",
    "--date-order",
    "--untracked-files",
    "--ignored",
    "--branch",
    "--others",
    "--modified",
    "--deleted",
    "--exclude-standard",
    "--ignore-case",
    "--regexp-ignore-case",
    "--extended-regexp",
    "--fixed-strings",
    "--perl-regexp",
    "--all-match",
    "--invert-grep",
    "--ignore-all-space",
    "--ignore-space-change",
    "--ignore-blank-lines",
    "--is-ancestor",
    "--fork-point",
    "--octopus",
    "--independent",
    "--hash",
    "--dereference",
    "--always",
    "--name-only",
    "--no-index",
    "--normalize",
    "--allow-onelevel",
    "--contains",
    "--no-contains",
    "--merged",
    "--no-merged",
    "--points-at",
    "-p",
    "-s",
    "-sb",
    "-b",
    "-w",
    "-i",
    "-E",
    "-F",
    "-P",
    "-c",
    "-d",
    "-m",
    "-o",
    "-u",
    "-uno",
    "-uall",
    "-unormal",
    "-z",
    "-r",
    "-t",
    "-v",
];
/// Flags read only in their attached form, so the value can never be taken for
/// the next operand or the next operand for the value.
const GIT_READ_VALUE_FLAGS: &[&str] = &[
    "--format=",
    "--pretty=",
    "--date=",
    "--abbrev=",
    "--since=",
    "--until=",
    "--after=",
    "--before=",
    "--author=",
    "--committer=",
    "--grep=",
    "--skip=",
    "--unified=",
    "--find-renames=",
    "--find-copies=",
    "--stat=",
    "--short=",
    "--word-diff=",
    "--diff-filter=",
    "--untracked-files=",
    "--ignored=",
    GIT_SORT_FLAG,
    "--count=",
    "--exclude=",
    "--contains=",
    "--merged=",
    "--no-merged=",
    "--points-at=",
];
const GIT_FORMAT_FLAGS: &[&str] = &["--format=", "--pretty="];
const GIT_SORT_FLAG: &str = "--sort=";
/// What has git verify a signature, which runs gpg: placeholders such as `%G?`
/// and `%GS`, and a field, as in `%(signature:key)`.
const GIT_SIGNATURE_PLACEHOLDER: char = 'G';
const GIT_SIGNATURE_FIELD: &str = "signature";
/// What can stand between the `%` and either name, as in `%-GS` and
/// `%(*signature)`.
const GIT_FIELD_PREFIXES: [char; 5] = ['+', '-', ' ', '(', '*'];
const GIT_LIST_FLAGS: &[&str] = &["--list", "-l", "--no-color", "--color=never"];
const GIT_BRANCH_FLAGS: &[&str] = &["--all", "-a", "--remotes", "-r", "--verbose", "-v", "-vv"];
const RG: &str = "rg";
const PATTERN_FILE_FLAG: &str = "-f";
/// Flags that read past what a rule reviewed, beside those that run a command,
/// which `command_flag` finds.
const RG_DENIED_FLAGS: &[&str] = &["--pre-glob", "--search-zip", "--follow", "-L", "-z"];
const GREP: &str = "grep";
/// grep's flag set is small and settled, so it is read as an allow-list: a flag
/// a future release adds costs a prompt instead of quietly widening what a
/// read-only agent may run. `--file` and `--exclude-from` read a path nobody
/// reviewed, and `-R` follows every symlink it meets rather than only the ones
/// named on the command line, which no textual check can see. All three are
/// absent below rather than denied. A digit is a switch: `-5` is `-C 5`.
/// `--context` is in both lists, because the BSD one takes a value only after
/// `=`.
const GREP_OPTIONS: Options = Options::switches(
    "EFGHIPTUZabchilnoqrsvwxyz0123456789",
    &[
        "--basic-regexp",
        "--binary",
        "--byte-offset",
        "--color",
        "--colour",
        "--context",
        "--count",
        "--extended-regexp",
        "--files-with-matches",
        "--files-without-match",
        "--fixed-strings",
        "--ignore-case",
        "--initial-tab",
        "--invert-match",
        "--line-buffered",
        "--line-number",
        "--line-regexp",
        "--no-filename",
        "--no-group-separator",
        "--no-ignore-case",
        "--no-messages",
        "--null",
        "--null-data",
        "--only-matching",
        "--perl-regexp",
        "--quiet",
        "--recursive",
        "--silent",
        "--text",
        "--with-filename",
        "--word-regexp",
    ],
)
.valued(
    "ABCem",
    &[
        "--after-context",
        "--before-context",
        "--binary-files",
        "--context",
        "--exclude",
        "--exclude-dir",
        "--group-separator",
        "--include",
        "--label",
        "--max-count",
        "--regexp",
    ],
);
/// Only what finds the search pattern among ripgrep's words: its flags are
/// judged by `RG_DENIED_FLAGS`. A flag missing here leaves the pattern
/// unplaced, and then every word is confined like a path. `--file` and
/// `--ignore-file` are missing for that, because their values are files to
/// read, and so is every flag that follows links or starts a program.
const RG_OPTIONS: Options = Options::switches(
    "0FHINPSUVabchilnopqsuvwx.",
    &[
        "--auto-hybrid-regex",
        "--binary",
        "--block-buffered",
        "--byte-offset",
        "--case-sensitive",
        "--column",
        "--count",
        "--count-matches",
        "--crlf",
        "--debug",
        "--files",
        "--files-with-matches",
        "--files-without-match",
        "--fixed-strings",
        "--glob-case-insensitive",
        "--heading",
        "--help",
        "--hidden",
        "--ignore",
        "--ignore-case",
        "--ignore-dot",
        "--ignore-exclude",
        "--ignore-file-case-insensitive",
        "--ignore-files",
        "--ignore-global",
        "--ignore-messages",
        "--ignore-parent",
        "--ignore-vcs",
        "--include-zero",
        "--invert-match",
        "--json",
        "--line-buffered",
        "--line-number",
        "--line-regexp",
        "--max-columns-preview",
        "--messages",
        "--mmap",
        "--multiline",
        "--multiline-dotall",
        "--no-auto-hybrid-regex",
        "--no-binary",
        "--no-block-buffered",
        "--no-byte-offset",
        "--no-column",
        "--no-config",
        "--no-context-separator",
        "--no-crlf",
        "--no-encoding",
        "--no-filename",
        "--no-fixed-strings",
        "--no-follow",
        "--no-glob-case-insensitive",
        "--no-heading",
        "--no-hidden",
        "--no-ignore",
        "--no-ignore-dot",
        "--no-ignore-exclude",
        "--no-ignore-file-case-insensitive",
        "--no-ignore-files",
        "--no-ignore-global",
        "--no-ignore-messages",
        "--no-ignore-parent",
        "--no-ignore-vcs",
        "--no-include-zero",
        "--no-invert-match",
        "--no-json",
        "--no-line-buffered",
        "--no-line-number",
        "--no-max-columns-preview",
        "--no-messages",
        "--no-mmap",
        "--no-multiline",
        "--no-multiline-dotall",
        "--no-one-file-system",
        "--no-pcre2",
        "--no-pcre2-unicode",
        "--no-pre",
        "--no-require-git",
        "--no-search-zip",
        "--no-sort-files",
        "--no-stats",
        "--no-text",
        "--no-trim",
        "--no-unicode",
        "--null",
        "--null-data",
        "--one-file-system",
        "--only-matching",
        "--passthru",
        "--pcre2",
        "--pcre2-unicode",
        "--pcre2-version",
        "--pretty",
        "--quiet",
        "--require-git",
        "--smart-case",
        "--sort-files",
        "--stats",
        "--stop-on-nonmatch",
        "--text",
        "--trace",
        "--trim",
        "--type-list",
        "--unicode",
        "--unrestricted",
        "--version",
        "--vimgrep",
        "--with-filename",
        "--word-regexp",
    ],
)
.valued(
    "ABCEMTdegjmrt",
    &[
        "--after-context",
        "--before-context",
        "--color",
        "--colors",
        "--context",
        "--context-separator",
        "--dfa-size-limit",
        "--encoding",
        "--engine",
        "--field-context-separator",
        "--field-match-separator",
        "--glob",
        "--hyperlink-format",
        "--iglob",
        "--max-columns",
        "--max-count",
        "--max-depth",
        "--max-filesize",
        "--path-separator",
        "--regex-size-limit",
        "--regexp",
        "--replace",
        "--sort",
        "--sortr",
        "--threads",
        "--type",
        "--type-add",
        "--type-clear",
        "--type-not",
    ],
);
/// Flags that give grep or ripgrep its patterns some other way, or none at
/// all, so that its first operand is a path. The ones that name a file of
/// patterns are in no grammar here.
const PATTERN_SOURCES: &[&str] = &["-e", "--regexp", "--files", "--type-list"];
/// Flags that make ripgrep list something instead of searching.
const RG_LISTS: &[&str] = &["--files", "--type-list"];
/// Flags that make ripgrep search all the same when they follow one of
/// `RG_LISTS`.
const RG_SEARCHES: &[&str] = &[
    "-c",
    "-l",
    "--count",
    "--count-matches",
    "--files-with-matches",
    "--files-without-match",
    "--json",
];
/// Only what finds the folders among the words of `ls`, all of whose flags
/// read. `-D`, `-I`, `-T`, and `-w` are absent, because each takes a value on
/// one system and none on another.
const LS_OPTIONS: Options = Options::switches(
    "1ABCFGHLNQRSUXZabcdfghiklmnopqrstuvx",
    &[
        "--all",
        "--almost-all",
        "--author",
        "--classify",
        "--color",
        "--context",
        "--dereference",
        "--dereference-command-line",
        "--dereference-command-line-symlink-to-dir",
        "--directory",
        "--dired",
        "--escape",
        "--file-type",
        "--full-time",
        "--group-directories-first",
        "--hide-control-chars",
        "--human-readable",
        "--hyperlink",
        "--ignore-backups",
        "--inode",
        "--kibibytes",
        "--literal",
        "--no-group",
        "--numeric-uid-gid",
        "--quote-name",
        "--recursive",
        "--reverse",
        "--show-control-chars",
        "--si",
        "--size",
        "--zero",
    ],
)
.valued(
    "",
    &[
        "--block-size",
        "--format",
        "--hide",
        "--ignore",
        "--indicator-style",
        "--quoting-style",
        "--sort",
        "--tabsize",
        "--time",
        "--time-style",
        "--width",
    ],
);
const FIND: &str = "find";
/// Flags that follow links or read a list of paths nobody reviewed, beside
/// those that run a command or write, which `command_flag` finds.
const FIND_DENIED_FLAGS: &[&str] = &["-L", "-H", "-files0-from"];
/// What can stand first in a `find` that names no folder: an option or a part
/// of its expression.
const FIND_WITHOUT_START: [char; 3] = ['-', '(', '!'];
/// Keeps `find` from following links, as it does anyway.
const FIND_STAYS: &str = "-P";
/// Names a folder to start in to the BSD `find`, also in the same word.
const FIND_START_FLAG: &str = "-f";
/// Parts of an expression whose value is no file. The ones that compare with a
/// file are absent.
const FIND_TEXT_TESTS: &[&str] = &[
    "-amin",
    "-atime",
    "-cmin",
    "-context",
    "-ctime",
    "-fstype",
    "-gid",
    "-group",
    "-ilname",
    "-iname",
    "-inum",
    "-ipath",
    "-iregex",
    "-iwholename",
    "-links",
    "-lname",
    "-maxdepth",
    "-mindepth",
    "-mmin",
    "-mtime",
    "-name",
    "-path",
    "-perm",
    "-printf",
    "-regex",
    "-regextype",
    "-size",
    "-type",
    "-uid",
    "-used",
    "-user",
    "-wholename",
    "-xtype",
];
const DF: &str = "df";
/// Writes what the machine still holds in memory to its disks.
const DF_DENIED_FLAGS: &[&str] = &["--sync"];
const SORT: &str = "sort";
/// `-o`, `-T`, and `--compress-program` write or run something, and
/// `--files0-from` and `--random-source` read a path nobody reviewed, so all
/// are absent.
const SORT_OPTIONS: Options = Options::switches(
    "urnhgfbdiMsVcCz",
    &[
        "--unique",
        "--reverse",
        "--numeric-sort",
        "--human-numeric-sort",
        "--general-numeric-sort",
        "--ignore-case",
        "--ignore-leading-blanks",
        "--dictionary-order",
        "--ignore-nonprinting",
        "--month-sort",
        "--stable",
        "--version-sort",
        "--check",
        "--zero-terminated",
    ],
)
.valued("kt", &["--key", "--field-separator"]);
const SED: &str = "sed";
const DIFF: &str = "diff";
const LS: &str = "ls";
const JQ: &str = "jq";
/// `-f`, `-L`, `--slurpfile` and `--rawfile` read a file nobody reviewed,
/// `--arg` takes two words, and behind `--args` no word is a file, so all are
/// absent.
const JQ_OPTIONS: Options = Options::switches(
    "CMRSacejnrs",
    &[
        "--ascii-output",
        "--color-output",
        "--compact-output",
        "--exit-status",
        "--join-output",
        "--monochrome-output",
        "--null-input",
        "--raw-input",
        "--raw-output",
        "--raw-output0",
        "--seq",
        "--slurp",
        "--sort-keys",
        "--stream",
        "--tab",
    ],
)
.valued("", &["--indent"]);
/// What prints the environment or opens another file in a `jq` filter.
const JQ_REACHING_WORDS: [&str; 5] = ["env", "ENV", "import", "include", "modulemeta"];
/// The files of the home folder that `jq` runs ahead of every filter.
const JQ_STARTUP_FILES: [&str; 2] = [".jq", "jq/main.jq"];
const PS: &str = "ps";
/// Without `-D`, because `ps` reads what is attached to it again as flags.
const PS_OPTIONS: Options = Options::switches(
    "AFHLMNPTZacdefjlmwxy",
    &[
        "--forest",
        "--headers",
        "--help",
        "--no-headers",
        "--version",
    ],
)
.valued("CGOUgopqstu", &["--pid", "--ppid", "--sort"]);
/// The short flags that make sense to `ps` beside its UNIX `-e`: those that
/// come with columns of their own, and those around a list of columns.
const PS_BESIDE_EVERY_PROCESS: [&str; 2] = ["eFHLfjlw", "eLopw"];
/// What a word of `ps` without a dash may hold so that it takes no other word
/// for a value: BSD flags and the number of a process. `e` is left out, because
/// it shows environments.
const PS_BSD_SWITCHES: &str = "0123456789HMSTXZacfghjlmnrsuvwx";
const ECHO: &str = "echo";
const PRINTF: &str = "printf";
const TAIL: &str = "tail";
/// Follows a file, alone or behind a count, as in `-5f`.
const TAIL_FOLLOW_FLAG: &str = "-f";
/// Only what lets `tail` end by itself.
const TAIL_OPTIONS: Options = Options::switches(
    "qvz0123456789",
    &["--quiet", "--silent", "--verbose", "--zero-terminated"],
)
.valued("cn", &["--bytes", "--lines"]);
const TR: &str = "tr";
const TREE: &str = "tree";
/// The flags of `tree` whose value is the next word, also where more flags
/// follow them in their own word: `tree -Lo 2 OUT` writes `OUT`.
const TREE_VALUED: &str = "ILP";
const UNIQ: &str = "uniq";
const END_OF_FLAGS: &str = "--";
pub(crate) const REFUSAL_LEAD: &str = "This line does more than read.";
const FILE_TOOLS: &str = "Read files with file_read, file_grep, or file_glob instead.";
const CODE_TOOL: &str = "Use the code tool to compute, or file_grep to search.";
const WEB_TOOL: &str = "Use webfetch to read a URL.";
const URL_READERS: &[&str] = &["curl", "wget"];
const AWK: &str = "awk";
const CONTROL_FLOW_REFUSAL: &str = "It runs loops or conditions. Run each command on its own.";
const REDIRECT_REFUSAL: &str = "It writes through a redirect or feeds a command text from a \
     heredoc or here-string. Drop the redirect, or read the file with file_read.";
const DYNAMIC_REFUSAL: &str = "Part of it is only known when it runs, such as `$VAR`, `$(...)` or a \
     bare `*.md`. Spell out the values. Name files as `./*.md`, and quote a pattern for a flag, as \
     in `--include='*.md'`.";
const WORD_REFUSAL: &str =
    "has a word that is only known when it runs. Spell it out, or quote it if it is text.";
const WRAPPER_REFUSAL: &str =
    "It runs a command through another program, such as `xargs` or `env`. Run the command itself.";
const INLINE_SCRIPT_REFUSAL: &str = "It runs inline code through an interpreter.";
const INDIRECT_REFUSAL: &str = "It runs code through `eval` or `source`.";
const PRIVILEGE_REFUSAL: &str = "It runs with elevated privileges.";
pub(crate) const UNPARSED_REFUSAL: &str = "Caudra couldn't read it. Run each command on its own.";
const UNKNOWN_SHELL_REFUSAL: &str = "Caudra can't read the commands of this machine's shell.";
const PS_REFUSAL: &str = "`ps` shows the commands of every space.";
const JQ_FILTER_REFUSAL: &str = "A `jq` filter that holds `env`, `ENV`, `import`, `include` or \
     `modulemeta` can read more than its input. Caudra also refuses these words in a string or a \
     comment. Only a field may have such a name, directly behind a dot, as in `.env`. Otherwise \
     read the file with file_read.";
const JQ_STARTUP_REFUSAL: &str = "`jq` runs `~/.jq` or `~/jq/main.jq` ahead of its filter, and such \
     a file can read anything. Caudra found one, or couldn't look for it. Read the input with \
     file_read, or use the code tool to compute.";
const SPELL_OUT: &str = "Name each path in full, as a word of its own.";
const DEVICE_REFUSAL: &str = "is a device or a pipe. Reading it can take input that another \
     program waits for. Name only files and folders.";
const UNFOLLOWED_REFUSAL: &str = "leads where Caudra can't follow it. Shorten it, or read the \
     file with file_read.";
const LEAVING_REFUSAL: &str = "can leave the folders it names through a link or a submodule. \
     Name single files, or drop the flag that follows them.";
const REPOSITORY_REFUSAL: &str = "Run git in a checkout, or read the files with file_read.";
const URL_SCHEME_END: &str = "://";
const URL_SCHEME_PUNCTUATION: &str = "+.-";
const HOME_PREFIX: char = '~';
const PART_SEPARATORS: [char; 2] = ['=', ':'];
const CD: &str = "cd";
const UNSET: &str = "unset";
const SET: &str = "set";
/// The variables Bash itself reads to find commands, directories, and startup files. Without
/// `PATH` it looks in the working directory, so `unset PATH; make` runs `./make`.
pub(crate) const SHELL_STATE_VARIABLES: &[&str] = &[
    "PATH", "HOME", "CDPATH", "PWD", "OLDPWD", "IFS", "ENV", "BASH_ENV",
];
/// `awk` is absent on purpose rather than deny-listed: `system()` and `print >`
/// are reached from inside the script, so no flag list can exclude them. The
/// same is true of `sed`, which is why `sed` is recognized by its script rather
/// than by its flags and is not in the list below.
const READ_ONLY_COMMANDS: &[&str] = &[
    "[", "basename", "cat", "cd", "dirname", ECHO, "head", LS, "pwd", "readlink", "realpath",
    "stat", TAIL, "test", "true", "uname", "which",
];
/// Commands that open what they name and nothing below it, unless one of
/// `RECURSIVE_FLAGS` says so. Every other command counts as one that opens
/// all of a folder.
const NAMED_ONLY: &[&str] = &[
    "[",
    "basename",
    "cat",
    CD,
    "cmp",
    LOOKUP_COMMAND,
    "comm",
    "cut",
    "date",
    DF,
    "dirname",
    ECHO,
    "file",
    GREP,
    "head",
    JQ,
    LS,
    "md5sum",
    "nl",
    "paste",
    PRINTF,
    "pwd",
    "readlink",
    "realpath",
    SED,
    SET,
    "sha1sum",
    "sha256sum",
    SORT,
    "stat",
    TAIL,
    "test",
    TR,
    "true",
    LOOKUP_TYPE,
    "uname",
    UNIQ,
    UNSET,
    "wc",
    "which",
];
const RECURSIVE_FLAGS: &[(&str, &[&str])] =
    &[(GREP, &["-r", "--recursive"]), (LS, &["-R", "--recursive"])];
/// Flags that lead a command out of the folders it names, through the links in
/// them or into submodules.
const LEAVING_FLAGS: &[(&str, &[&str])] = &[
    (FIND, &["-follow"]),
    (GIT, &["--recurse-submodules"]),
    (LS, &["-L", "--dereference"]),
];
/// Readers that take every operand as a path to read, so a safe glob among
/// them only names more of the same. `echo` and the name tools print or
/// resolve what they are given instead, and `uniq` writes its second operand.
const GLOB_READERS: &[&str] = &[
    "cat",
    "cmp",
    "comm",
    "cut",
    DIFF,
    "du",
    "file",
    "head",
    LS,
    "md5sum",
    "nl",
    "paste",
    "sha1sum",
    "sha256sum",
    SORT,
    "stat",
    TAIL,
    TREE,
    "wc",
];
/// `--files0-from` takes its operands from a file nobody reviewed, and the
/// dereference flags walk out of the project through a symlink. Both are
/// absent rather than denied, so a new flag has to be added here to be allowed.
const DU_OPTIONS: Options = Options::switches(
    "0Pabchklmsx",
    &[
        "--all",
        "--apparent-size",
        "--bytes",
        "--count-links",
        "--human-readable",
        "--inodes",
        "--null",
        "--one-file-system",
        "--separate-dirs",
        "--si",
        "--summarize",
        "--time",
        "--total",
    ],
)
.valued(
    "Bdt",
    &[
        "--block-size",
        "--exclude",
        "--max-depth",
        "--threshold",
        "--time-style",
    ],
);
const CHECKSUM_OPTIONS: Options =
    Options::switches("btz", &["--binary", "--text", "--tag", "--zero"]);
/// Each reader's flags, read as an allow-list. Checksums are listed without
/// `--check`, which takes its files from a list nobody reviewed, and `diff`
/// without `-l`, which pipes through `pr`.
const READERS: &[(&str, Options)] = &[
    ("du", DU_OPTIONS),
    (
        "wc",
        Options::switches(
            "Lclmw",
            &[
                "--bytes",
                "--chars",
                "--lines",
                "--max-line-length",
                "--words",
            ],
        )
        .valued("", &["--total"]),
    ),
    (
        "file",
        Options::switches(
            "bhi",
            &[
                "--brief",
                "--mime",
                "--mime-type",
                "--mime-encoding",
                "--no-dereference",
            ],
        ),
    ),
    (
        TREE,
        Options::switches("adfips", &["--dirsfirst", "--noreport"]).valued(TREE_VALUED, &[]),
    ),
    (SORT, SORT_OPTIONS),
    (
        UNIQ,
        Options::switches(
            "Dcdiuz",
            &[
                "--all-repeated",
                "--count",
                "--group",
                "--ignore-case",
                "--repeated",
                "--unique",
                "--zero-terminated",
            ],
        )
        .valued("fsw", &["--check-chars", "--skip-chars", "--skip-fields"]),
    ),
    (
        "cut",
        Options::switches(
            "nsz",
            &["--complement", "--only-delimited", "--zero-terminated"],
        )
        .valued(
            "bcdf",
            &[
                "--bytes",
                "--characters",
                "--delimiter",
                "--fields",
                "--output-delimiter",
            ],
        ),
    ),
    (
        TR,
        Options::switches(
            "Ccdst",
            &[
                "--complement",
                "--delete",
                "--squeeze-repeats",
                "--truncate-set1",
            ],
        ),
    ),
    (
        "cmp",
        Options::switches(
            "bls",
            &["--print-bytes", "--quiet", "--silent", "--verbose"],
        )
        .valued("in", &["--bytes", "--ignore-initial"]),
    ),
    (
        "comm",
        Options::switches(
            "123z",
            &[
                "--check-order",
                "--nocheck-order",
                "--total",
                "--zero-terminated",
            ],
        )
        .valued("", &["--output-delimiter"]),
    ),
    (
        "paste",
        Options::switches("sz", &["--serial", "--zero-terminated"]).valued("d", &["--delimiters"]),
    ),
    (
        "nl",
        Options::switches("p", &["--no-renumber"]).valued(
            "bdfhilnsvw",
            &[
                "--body-numbering",
                "--footer-numbering",
                "--header-numbering",
                "--join-blank-lines",
                "--line-increment",
                "--number-format",
                "--number-separator",
                "--number-width",
                "--section-delimiter",
                "--starting-line-number",
            ],
        ),
    ),
    (
        DIFF,
        Options::switches(
            "Nqru",
            &[
                "--brief",
                "--color",
                "--new-file",
                "--recursive",
                "--unified",
            ],
        )
        .valued("U", &[]),
    ),
    ("md5sum", CHECKSUM_OPTIONS),
    ("sha1sum", CHECKSUM_OPTIONS),
    ("sha256sum", CHECKSUM_OPTIONS),
    (JQ, JQ_OPTIONS),
];

/// A getopt command line's grammar: one-letter switches, one-letter flags that
/// take the rest of their cluster or the next word as a value, and long flags
/// without and with one. A long flag may always carry its value after `=`. One
/// in both lists takes the next word on some systems only, so without an `=` it
/// is unknown.
struct Options {
    switches: &'static str,
    valued: &'static str,
    long: &'static [&'static str],
    long_valued: &'static [&'static str],
}

enum Word<'a> {
    Operand,
    /// `name` leaves out a value the word carries.
    Flag {
        name: &'a str,
        takes_next: bool,
    },
    Unknown,
}

/// What a getopt command line's words are: the names of the flags, the
/// operands, and the values flags took from the word after them.
#[derive(Default)]
struct Parsed<'a> {
    flags: Vec<&'a str>,
    operands: Vec<usize>,
    values: Vec<usize>,
}

impl Parsed<'_> {
    /// Whether one of `flags` was given. Unlike `denies`, this takes no value,
    /// operand or longer name for one.
    fn has(&self, flags: &[&str]) -> bool {
        self.flags.iter().any(|name| {
            flags
                .iter()
                .any(|flag| name == flag || hides_in_cluster(name, flag))
        })
    }

    /// Whether the word at `index` is ahead of every operand.
    fn precedes_operands(&self, index: usize) -> bool {
        self.operands.first().is_none_or(|first| index < *first)
    }
}

impl Options {
    const fn switches(switches: &'static str, long: &'static [&'static str]) -> Self {
        Self {
            switches,
            valued: "",
            long,
            long_valued: &[],
        }
    }

    const fn valued(self, valued: &'static str, long_valued: &'static [&'static str]) -> Self {
        Self {
            valued,
            long_valued,
            ..self
        }
    }

    fn word<'a>(&self, argument: &'a str) -> Word<'a> {
        let Some(flags) = argument.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            return Word::Operand;
        };
        if flags.starts_with('-') {
            let (name, attached) = argument
                .split_once('=')
                .map_or((argument, false), |(name, _)| (name, true));
            return match (self.long.contains(&name), self.long_valued.contains(&name)) {
                (false, false) => Word::Unknown,
                (true, true) if !attached => Word::Unknown,
                (_, valued) => Word::Flag {
                    name,
                    takes_next: valued && !attached,
                },
            };
        }
        for (position, letter) in flags.char_indices() {
            if self.valued.contains(letter) {
                let value = &flags[position + letter.len_utf8()..];
                return Word::Flag {
                    name: &argument[..argument.len() - value.len()],
                    takes_next: value.is_empty(),
                };
            }
            if !self.switches.contains(letter) {
                return Word::Unknown;
            }
        }
        Word::Flag {
            name: argument,
            takes_next: false,
        }
    }

    /// Whether every flag is one this grammar names. A word a flag takes as
    /// its value is judged as a word of its own, so one that looks like a flag
    /// has to be a known one. A `--` it takes does not end the flags.
    ///
    /// Abbreviations are deliberately not resolved: `--cont` costs a prompt
    /// rather than an allowance, which is the safe direction for an allow-list.
    fn admits(&self, arguments: &[&str]) -> bool {
        let mut taken = false;
        for argument in arguments {
            if *argument == END_OF_FLAGS && !taken {
                return true;
            }
            match self.word(argument) {
                Word::Operand => taken = false,
                Word::Flag { takes_next, .. } => taken = takes_next,
                Word::Unknown => return false,
            }
        }
        true
    }

    /// What each word is, or `None` at a flag this grammar does not name, which
    /// leaves where the operands start unknown.
    fn parse<'a>(&self, arguments: &[&'a str]) -> Option<Parsed<'a>> {
        let mut parsed = Parsed::default();
        let mut index = 0;
        while let Some(&argument) = arguments.get(index) {
            index += 1;
            if argument == END_OF_FLAGS {
                parsed.operands.extend(index..arguments.len());
                break;
            }
            match self.word(argument) {
                Word::Operand => parsed.operands.push(index - 1),
                Word::Flag { name, takes_next } => {
                    parsed.flags.push(name);
                    if takes_next && index < arguments.len() {
                        parsed.values.push(index);
                        index += 1;
                    }
                }
                Word::Unknown => return None,
            }
        }
        Some(parsed)
    }
}

fn reader_options(executable: &str) -> Option<&'static Options> {
    READERS
        .iter()
        .find(|(reader, _)| *reader == executable)
        .map(|(_, options)| options)
}

/// The grammar that finds the operands among the words of a command.
fn operand_options(executable: &str) -> Option<&'static Options> {
    match executable {
        GREP => Some(&GREP_OPTIONS),
        LS => Some(&LS_OPTIONS),
        RG => Some(&RG_OPTIONS),
        executable => reader_options(executable),
    }
}

/// What the words of a command are, or `None` when that is not sure.
fn told_words<'a>(
    executable: &str,
    arguments: &[&'a str],
    globs: &[Option<&str>],
) -> Option<Parsed<'a>> {
    let parsed = operand_options(executable)?.parse(arguments)?;
    // A flag takes one of the names a glob passes. Another one would be the
    // first operand, and no word behind it is what it seems.
    let shifts = parsed
        .values
        .iter()
        .any(|&value| glob_at(globs, value).is_some() && parsed.precedes_operands(value));
    let lists_or_searches = parsed.has(RG_LISTS) && parsed.has(RG_SEARCHES);
    (!shifts && !lists_or_searches).then_some(parsed)
}

/// Reports whether every command in an analyzed line only observes.
///
/// `opaque` means the analysis could not account for part of the line, so the
/// reviewed text describes less than the command does and nothing about it can
/// be trusted.
#[cfg(test)]
fn is_read_only(analysis: &ShellCommandAnalysis, opaque: bool) -> bool {
    !opaque
        && !analysis.scopes.is_empty()
        && analysis
            .scopes
            .iter()
            .all(|scope| scope_is_read_only(scope, &[]))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum NotReadOnly {
    #[error("command source differs from its normalized scope")]
    SourceMismatch,
    #[error("command arguments are not fully decoded")]
    UndecodableWord,
    #[error("executable has no deterministic read-only rule")]
    UnknownCommand,
    #[error("invocation is not supported by the executable's read-only rule")]
    UnsupportedInvocation,
    #[error("filter may read more than its input")]
    ReachingFilter,
    #[error("a file of the home folder may run first")]
    StartupFile,
}

pub(crate) fn scope_is_read_only(scope: &ShellCommandScope, globs: &[Option<&str>]) -> bool {
    shell_read_only_verdict(scope, globs).is_ok()
}

/// Classifies only the decoded command scope, not line effects or confinement.
/// A failure means read-only is unproven, not that the command writes.
///
/// `globs` holds each argument's pattern when it is a safe glob. One reads as
/// its own text where its matches can only be paths to read, which never
/// start with a dash, and confinement expands it.
pub(crate) fn shell_read_only_verdict(
    scope: &ShellCommandScope,
    globs: &[Option<&str>],
) -> Result<(), NotReadOnly> {
    verdict(scope, globs, only_reads)
}

fn verdict(
    scope: &ShellCommandScope,
    globs: &[Option<&str>],
    judge: impl Fn(&str, &[&str]) -> Result<(), NotReadOnly>,
) -> Result<(), NotReadOnly> {
    let arguments = decoded_arguments(scope, globs)?;
    if version_probe(&scope.executable, &arguments) {
        return Ok(());
    }
    judge(&scope.executable, &arguments)
}

/// The words of a command that names its program as the rules here do.
fn decoded_arguments<'a>(
    scope: &'a ShellCommandScope,
    globs: &[Option<&'a str>],
) -> Result<Vec<&'a str>, NotReadOnly> {
    if scope.source != scope.normalized {
        return Err(NotReadOnly::SourceMismatch);
    }
    // Reading every flag is the whole basis for calling `git`, `rg`, and `find`
    // observers, and a word that does not mean its own text could be any of the
    // denied ones. Plan mode gates on this answer alone, so it cannot defer the
    // question to the confinement check the way the permission path does.
    reviewed_arguments(scope, globs)
        .filter(|arguments| globs_name_read_paths(&scope.executable, arguments, globs))
        .ok_or(NotReadOnly::UndecodableWord)
}

fn only_reads(executable: &str, arguments: &[&str]) -> Result<(), NotReadOnly> {
    let read_only = match executable {
        GIT => git_is_read_only(arguments),
        RG => {
            !runs_flagged_command(RG, arguments)
                && !denies(arguments, RG_DENIED_FLAGS)
                && !attaches(arguments, PATTERN_FILE_FLAG)
        }
        GREP => GREP_OPTIONS.admits(arguments),
        JQ if jq_reaches_further(arguments) => return Err(NotReadOnly::ReachingFilter),
        executable if let Some(options) = reader_options(executable) => {
            options.admits(arguments)
                // `uniq` writes its second operand, and the BSD one takes every
                // word behind the first for an operand.
                && (executable != UNIQ
                    || options.parse(arguments).is_some_and(|parsed| {
                        let first = parsed.operands.first();
                        first.is_none_or(|first| first + 1 == arguments.len())
                    }))
                && (executable != TREE || !arguments.iter().any(|word| hides_a_tree_flag(word)))
        }
        FIND => !runs_flagged_command(FIND, arguments) && !denies(arguments, FIND_DENIED_FLAGS),
        DF => !denies(arguments, DF_DENIED_FLAGS),
        SED => sed_only_prints(arguments),
        "date" => arguments.iter().all(|argument| {
            matches!(*argument, "-u" | "--utc" | "--universal") || argument.starts_with('+')
        }),
        PRINTF => {
            arguments
                .first()
                .is_some_and(|format| !format.starts_with('-') || *format == END_OF_FLAGS)
                && tests_or_prints(&[&[PRINTF], arguments].concat())
        }
        LOOKUP_COMMAND | LOOKUP_TYPE => name_lookup(executable, arguments),
        PS => ps_hides_environments(arguments),
        UNSET | SET => inert_variables(executable, arguments),
        executable if READ_ONLY_COMMANDS.contains(&executable) => true,
        _ => return Err(NotReadOnly::UnknownCommand),
    };
    if read_only {
        Ok(())
    } else {
        Err(NotReadOnly::UnsupportedInvocation)
    }
}

/// Whether letters that `tree` may read as flags follow one of `TREE_VALUED`.
/// Digits behind `-L` are its level.
fn hides_a_tree_flag(word: &str) -> bool {
    let cluster = word.strip_prefix('-').unwrap_or_default();
    let flag = cluster.trim_start_matches(|letter| !TREE_VALUED.contains(letter));
    flag.len() > 1 && !flag.strip_prefix('L').is_some_and(decimal)
}

/// Whether `ps` surely leaves out the environment of the processes it shows. An
/// `e` without a dash asks for it. A line that makes no sense as UNIX flags is
/// read again as BSD ones, and there `-e` asks for it too.
fn ps_hides_environments(arguments: &[&str]) -> bool {
    let mut suspects = arguments
        .iter()
        .enumerate()
        .filter(|(_, word)| word.contains(['e', 'E']))
        .peekable();
    if suspects.peek().is_none() {
        return true;
    }
    let Some(parsed) = PS_OPTIONS.parse(arguments) else {
        return false;
    };
    let is_unix = PS_BESIDE_EVERY_PROCESS.iter().any(|letters| {
        let mut short = parsed.flags.iter().filter(|flag| !flag.starts_with("--"));
        short.all(|flag| flag[1..].chars().all(|letter| letters.contains(letter)))
    });
    let takes_no_value = |word: &str| word.chars().all(|flag| PS_BSD_SWITCHES.contains(flag));
    // BSD flags such as `axo` take the next word for a list of columns.
    let lists_columns = parsed.operands.starts_with(&[0, 1])
        && arguments[0].strip_suffix('o').is_some_and(takes_no_value);
    let mut others = parsed
        .operands
        .iter()
        .skip(if lists_columns { 2 } else { 0 });
    // Any other BSD flag with a value takes even a flag for it, and then no word
    // behind it is what it seems.
    others.all(|&index| takes_no_value(arguments[index]))
        && suspects.all(|(index, word)| {
            if parsed.values.contains(&index) {
                !word.starts_with('-') || arguments[index - 1].starts_with("--")
            } else {
                parsed.operands.contains(&index) || word.starts_with("--") || is_unix
            }
        })
}

/// Whether the filter of `jq` holds one of `JQ_REACHING_WORDS`. A string counts
/// too, because `"\(env)"` runs what it holds. Directly behind a dot such a
/// word is a field.
fn jq_reaches_further(arguments: &[&str]) -> bool {
    let named = |letter: char| letter.is_ascii_alphanumeric() || letter == '_';
    let parsed = JQ_OPTIONS.parse(arguments);
    let filter = parsed.and_then(|parsed| parsed.operands.first().map(|&word| arguments[word]));
    filter.is_some_and(|filter| {
        JQ_REACHING_WORDS.iter().any(|word| {
            filter.match_indices(word).any(|(start, _)| {
                !filter[..start].ends_with(|letter| letter == '.' || named(letter))
                    && !filter[start + word.len()..].starts_with(named)
            })
        })
    })
}

/// [`only_reads`] for a command that runs with `home` as its `HOME`.
fn only_reads_with_home(
    executable: &str,
    arguments: &[&str],
    home: Option<&str>,
) -> Result<(), NotReadOnly> {
    only_reads(executable, arguments)?;
    if executable == JQ && home.is_none_or(starts_jq_with_a_file) {
        return Err(NotReadOnly::StartupFile);
    }
    Ok(())
}

/// Whether `jq` finds one of `JQ_STARTUP_FILES` in `home`. It passes over a
/// folder with such a name.
fn starts_jq_with_a_file(home: &str) -> bool {
    JQ_STARTUP_FILES
        .iter()
        .map(|file| Path::new(home).join(file))
        .any(|file| unfollowed(&file) || file.metadata().is_ok_and(|found| !found.is_dir()))
}

/// [`only_reads_with_home`] for an agent that may only read. Its commands find
/// the variables Caudra gave them, and they end.
fn reads_alone(
    executable: &str,
    arguments: &[&str],
    home: Option<&str>,
) -> Result<(), NotReadOnly> {
    match executable {
        UNSET => Err(NotReadOnly::UnknownCommand),
        TAIL if !tail_ends(arguments) => Err(NotReadOnly::UnsupportedInvocation),
        executable => only_reads_with_home(executable, arguments, home),
    }
}

/// Whether `tail` ends once it has read its files. `+5f` follows one too.
fn tail_ends(arguments: &[&str]) -> bool {
    !denies(arguments, &[TAIL_FOLLOW_FLAG])
        && TAIL_OPTIONS.parse(arguments).is_some_and(|parsed| {
            parsed
                .operands
                .iter()
                .all(|&operand| !arguments[operand].starts_with('+'))
        })
}

/// Why a line that runs with `home` is not a read, as a read-only agent is told
/// when its call is refused, or `None` when it is one.
pub(crate) fn refusal(facts: &ShellFacts, home: Option<&str>) -> Option<String> {
    let reason = match facts.read_opacity {
        Some(cause) => opacity_refusal(cause),
        None => facts.commands.iter().find_map(|command| {
            let cause = verdict(&command.scope, &command.globs, |executable, arguments| {
                reads_alone(executable, arguments, home)
            })
            .err()?;
            Some(command_refusal(&command.scope, &cause))
        })?,
    };
    Some(format!("{REFUSAL_LEAD} {reason}"))
}

/// Refuses a line unless each of its commands only reads, and only what the
/// file tools may open for the same agent.
pub(crate) fn check_read_only(
    shell: &PreparedShell,
    permissions: &PermissionManager,
) -> Result<(), NotRead> {
    let program = shell
        .bash_program()
        .map_err(|_| NotRead::Unproven(UNPARSED_REFUSAL.into()))?;
    let contexts = shell
        .bash_command_contexts()
        .map_err(|_| NotRead::Unproven(format!("{UNKNOWN_SHELL_REFUSAL} {FILE_TOOLS}")))?;
    check_commands(
        &shell_facts(program, &contexts),
        program.home(),
        permissions,
    )
}

fn check_commands(
    facts: &ShellFacts,
    home: Option<&str>,
    permissions: &PermissionManager,
) -> Result<(), NotRead> {
    if let Some(cause) = facts.read_opacity {
        return Err(NotRead::Unproven(opacity_refusal(cause)));
    }
    let mut opened = Opened::default();
    for command in &facts.commands {
        opened.add(command, home).map_err(NotRead::Unproven)?;
    }
    permissions
        .check_reads(opened.resources(&permissions.project_cwd()))
        .map_err(|refusal| NotRead::Closed(refusal.to_string()))?;
    // Only now, because this tells what is in a folder.
    if let Some(setting) = &opened.setting {
        return Err(NotRead::Unproven(format!("{setting} {FILE_TOOLS}")));
    }
    match opened.paths().find_map(|path| Some((path, doubt(path)?))) {
        Some((path, reason)) => Err(NotRead::Unproven(format!("`{}` {reason}", path.display()))),
        None => Ok(()),
    }
}

/// Why opening `path` may do something else than read what the walls judged.
fn doubt(path: &Path) -> Option<&'static str> {
    if unfollowed(path) {
        Some(UNFOLLOWED_REFUSAL)
    } else {
        is_device(path).then_some(DEVICE_REFUSAL)
    }
}

/// Whether something keeps Caudra from following `path`. It then judges the
/// path by its own text, which is right only when nothing is there.
fn unfollowed(path: &Path) -> bool {
    path.canonicalize().is_err_and(|error| match error.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => false,
        // A path that is too long, but on Windows a name that no file can have.
        ErrorKind::InvalidFilename => cfg!(unix),
        _ => true,
    })
}

/// What the commands of a line open: a path alone, or all that is below it too.
#[derive(Default)]
struct Opened {
    alone: Vec<PathBuf>,
    whole: Vec<PathBuf>,
    /// The first one that has git do more than read.
    setting: Option<RefusedSetting>,
}

impl Opened {
    /// Adds what `command` opens, or says why Caudra can't tell that it only
    /// reads. A version probe does not count as a read: a file of the project
    /// can name the program that answers it.
    fn add(&mut self, command: &CommandFacts, home: Option<&str>) -> Result<(), String> {
        let scope = &command.scope;
        let executable = scope.executable.as_str();
        let arguments = decoded_arguments(scope, &command.globs)
            .and_then(|arguments| reads_alone(executable, &arguments, home).map(|()| arguments))
            .map_err(|cause| command_refusal(scope, &cause))?;
        if executable == PS {
            return Err(PS_REFUSAL.into());
        }
        let Some(BashCwdSet::Known(directories)) = command.context.map(|context| &context.incoming)
        else {
            return Err(untold(&scope.source));
        };
        let whole = opens_whole_folders(executable, &arguments);
        let names_start = names_its_start(executable, &arguments, &command.globs);
        for directory in directories {
            let CommandPaths {
                listed,
                mut paths,
                git_folder,
            } = command_paths(scope, &command.globs, &command.reads, directory)?;
            // Ahead of what the globs match, so that no refusal names a file of
            // a closed folder.
            self.alone.push(directory.clone());
            self.alone.extend(listed);
            if let Some(folder) = &git_folder {
                let (opened, setting) = opened_by_git(folder).ok_or_else(|| {
                    format!(
                        "Caudra can't tell which repository git opens in {}. {REPOSITORY_REFUSAL}",
                        folder.display()
                    )
                })?;
                self.whole.extend(opened);
                self.setting = self.setting.take().or(setting);
            }
            if whole && !names_start {
                self.whole
                    .push(git_folder.unwrap_or_else(|| directory.clone()));
            }
            let opened = if whole {
                &mut self.whole
            } else {
                &mut self.alone
            };
            opened.append(&mut paths);
        }
        // A name that is not UTF-8 reaches the walls as another name.
        if self.paths().all(|path| path.to_str().is_some()) {
            Ok(())
        } else {
            Err(untold(&scope.source))
        }
    }

    fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.alone.iter().chain(&self.whole)
    }

    fn resources(&self, cwd: &Path) -> Vec<PermissionResource> {
        let alone = self.alone.iter().map(|path| {
            filesystem_permission_resource(
                PermissionResourceKind::File,
                path,
                PermissionResourceAccess::Read,
                cwd,
            )
        });
        let whole = self.whole.iter().map(|path| {
            filesystem_permission_resource(
                PermissionResourceKind::Directory,
                path,
                PermissionResourceAccess::Search,
                cwd,
            )
        });
        alone.chain(whole).collect()
    }
}

fn opens_whole_folders(executable: &str, arguments: &[&str]) -> bool {
    !NAMED_ONLY.contains(&executable) || takes_flag(RECURSIVE_FLAGS, executable, arguments)
}

/// Whether a command surely names the folder it starts in. Without a name it
/// starts in the one it runs in.
fn names_its_start(executable: &str, arguments: &[&str], globs: &[Option<&str>]) -> bool {
    if executable == FIND {
        return arguments
            .iter()
            .find(|word| **word != FIND_STAYS)
            .is_some_and(|word| !word.starts_with(FIND_WITHOUT_START));
    }
    let text = text_arguments(executable, arguments, globs);
    told_words(executable, arguments, globs).is_some_and(|parsed| {
        parsed
            .operands
            .iter()
            .any(|operand| !text.contains(operand))
    })
}

/// Whether a command can leave the folders it names. `diff` follows every link
/// it finds in them.
fn leaves_its_folders(executable: &str, arguments: &[&str]) -> bool {
    executable == DIFF || takes_flag(LEAVING_FLAGS, executable, arguments)
}

fn takes_flag(table: &[(&str, &[&str])], executable: &str, arguments: &[&str]) -> bool {
    table
        .iter()
        .any(|(command, flags)| *command == executable && denies(arguments, flags))
}

/// Whether `path` is one the file tools do not read because it is no file.
fn is_device(path: &Path) -> bool {
    path != Path::new(NULL_DEVICE)
        && path
            .metadata()
            .is_ok_and(|found| !found.is_file() && !found.is_dir())
}

fn opacity_refusal(cause: ShellOpacity) -> String {
    match cause {
        ShellOpacity::ControlFlow => CONTROL_FLOW_REFUSAL.into(),
        ShellOpacity::Redirect => REDIRECT_REFUSAL.into(),
        ShellOpacity::Dynamic => DYNAMIC_REFUSAL.into(),
        ShellOpacity::Wrapper => WRAPPER_REFUSAL.into(),
        ShellOpacity::InlineScript { .. } => format!("{INLINE_SCRIPT_REFUSAL} {CODE_TOOL}"),
        ShellOpacity::Indirect => INDIRECT_REFUSAL.into(),
        ShellOpacity::Privilege => PRIVILEGE_REFUSAL.into(),
        ShellOpacity::Unparsed => UNPARSED_REFUSAL.into(),
    }
}

fn command_refusal(scope: &ShellCommandScope, cause: &NotReadOnly) -> String {
    let source = &scope.source;
    let executable = scope.executable.as_str();
    match cause {
        NotReadOnly::UnknownCommand => format!(
            "Caudra doesn't know whether `{executable}` only reads. {}",
            pointer(executable)
        ),
        NotReadOnly::UnsupportedInvocation => format!(
            "Caudra doesn't know whether `{source}` only reads. One of its subcommands or flags \
             isn't on the read-only list. {FILE_TOOLS}"
        ),
        NotReadOnly::ReachingFilter => JQ_FILTER_REFUSAL.into(),
        NotReadOnly::StartupFile => JQ_STARTUP_REFUSAL.into(),
        NotReadOnly::UndecodableWord => format!("`{source}` {WORD_REFUSAL}"),
        NotReadOnly::SourceMismatch => format!(
            "`{source}` names its program by a path or in quotes. Use the bare name, \
             `{executable}`."
        ),
    }
}

/// The tool that does what an unknown command was likely reached for.
fn pointer(executable: &str) -> &'static str {
    if URL_READERS.contains(&executable) {
        WEB_TOOL
    } else if executable == AWK || versioned_interpreter(executable).is_some() {
        CODE_TOOL
    } else {
        FILE_TOOLS
    }
}

/// Whether every safe glob stands where its matches can only be paths to
/// read: among the operands of a `GLOB_READERS` command, after the pattern of
/// `grep` or `rg` or the filter of `jq`, or as a pathspec after `--` for `git`.
fn globs_name_read_paths(executable: &str, arguments: &[&str], globs: &[Option<&str>]) -> bool {
    let Some(first) = globs.iter().position(Option::is_some) else {
        return true;
    };
    let mut before = arguments.iter().take(first);
    match executable {
        GREP | RG => before.any(|argument| !argument.starts_with('-')),
        JQ => told_words(JQ, arguments, globs).is_some_and(|parsed| {
            let filter = parsed.operands.first();
            filter.is_some_and(|filter| *filter < first)
        }),
        GIT => before.any(|argument| *argument == END_OF_FLAGS),
        executable => GLOB_READERS.contains(&executable),
    }
}

fn version_probe(executable: &str, arguments: &[&str]) -> bool {
    let name = versioned_interpreter(executable).unwrap_or(executable);
    let [flag] = arguments else {
        return false;
    };
    VERSION_PROBES
        .iter()
        .any(|(probed, flags)| *probed == name && flags.contains(flag))
}

/// Whether `unset` or `set` changes nothing a later command reads: it clears
/// variables other than those Bash itself reads, or sets options that only
/// decide when the line stops and whether it is traced. Printing every
/// variable is not inert, because their values include credentials.
pub(crate) fn inert_variables(executable: &str, arguments: &[&str]) -> bool {
    let argv = [&[executable], arguments].concat();
    variable_effect(&argv).is_some_and(|effect| {
        effect != VariableEffect::Prints && effect.keeps(SHELL_STATE_VARIABLES)
    })
}

/// The global options a read-only git call may take, and the one of them
/// that moves it to another directory.
const GIT_READ_GLOBALS: &[&str] = &[
    "--no-pager",
    "-P",
    "--literal-pathspecs",
    "--no-optional-locks",
    GIT_DIRECTORY,
];
const GIT_DIRECTORY: &str = "-C";

/// Splits git's global options from its subcommand and what follows, and
/// returns the directories its `-C` options move it to, in order, or `None`
/// when it takes a global option a read does not.
fn read_git_globals<'a, 'b>(arguments: &'b [&'a str]) -> Option<(Vec<&'a str>, &'b [&'a str])> {
    let words: Vec<_> = arguments.iter().copied().map(Some).collect();
    let (globals, consumed) = git_globals(&words);
    globals
        .iter()
        .all(|global| GIT_READ_GLOBALS.contains(&global.flag))
        .then(|| {
            let directories = globals
                .iter()
                .filter(|global| global.flag == GIT_DIRECTORY)
                .filter_map(|global| global.value.flatten())
                .collect();
            (directories, &arguments[consumed..])
        })
}

fn runs_flagged_command(executable: &str, arguments: &[&str]) -> bool {
    let words: Vec<_> = arguments.iter().copied().map(Some).collect();
    command_flag(executable, &words).is_some()
}

fn git_is_read_only(arguments: &[&str]) -> bool {
    let Some((_, words)) = read_git_globals(arguments) else {
        return false;
    };
    let Some((&subcommand, arguments)) = words.split_first() else {
        return false;
    };
    match subcommand {
        "branch" if arguments == ["--show-current"] => true,
        "branch" | "tag" => {
            let mut listing = false;
            arguments.iter().all(|argument| {
                if matches!(*argument, "--list" | "-l") {
                    listing = true;
                }
                GIT_LIST_FLAGS.contains(argument)
                    || (subcommand == "branch" && GIT_BRANCH_FLAGS.contains(argument))
                    || (listing && !argument.starts_with('-'))
            })
        }
        "reflog" => match arguments {
            [] => true,
            ["show", ..] => git_read_arguments(words),
            _ => false,
        },
        "stash" => match arguments {
            ["list", ..] => git_read_arguments(words),
            ["show", rest @ ..] => {
                let plain = |letter: char| {
                    letter.is_ascii_alphanumeric() || GIT_STASH_SHOW_MARKS.contains(letter)
                };
                rest.iter().all(|word| word.chars().all(plain)) && git_read_arguments(words)
            }
            _ => false,
        },
        "worktree" => match arguments {
            ["list", rest @ ..] => rest
                .iter()
                .all(|argument| GIT_WORKTREE_LIST_FLAGS.contains(argument)),
            _ => false,
        },
        "remote" => match arguments {
            [] | ["-v" | "--verbose"] => true,
            ["get-url", flags @ .., name] => {
                !name.starts_with('-')
                    && flags.iter().all(|flag| matches!(*flag, "--push" | "--all"))
            }
            _ => false,
        },
        "grep" => !denies(arguments, GIT_GREP_DENIED_FLAGS),
        "cat-file" => match arguments {
            [mode, object] => {
                (GIT_CAT_FILE_FLAGS.contains(mode) || !mode.starts_with('-'))
                    && !object.starts_with('-')
            }
            _ => false,
        },
        subcommand => GIT_READ_SUBCOMMANDS.contains(&subcommand) && git_read_arguments(words),
    }
}

/// The flags whose value is text and may be the next word: what `-S` and `-G`
/// look for, and the lines of `-L`. To other subcommands the same letters mean
/// something else, as in `git blame -S FILE`.
fn git_text_flags(words: &[&str]) -> &'static [&'static str] {
    match words {
        ["log", ..] => &["-S", "-G", "-L"],
        ["diff" | "show", ..] | ["reflog", "show", ..] | ["stash", "list", ..] => &["-S", "-G"],
        ["blame", ..] => &["-L"],
        _ => &[],
    }
}

/// Where such a value is a word of its own. One that starts with a dash is
/// none, so that no version of git can read it another way. Neither is an empty
/// one, because git 2.43 aborts on it.
fn git_text_values(words: &[&str]) -> impl Iterator<Item = usize> {
    let flags = git_text_flags(words);
    let ends = words.iter().position(|word| *word == END_OF_FLAGS);
    (1..ends.unwrap_or(words.len())).filter(|&index| {
        let value = words[index];
        flags.contains(&words[index - 1]) && !value.is_empty() && !value.starts_with('-')
    })
}

/// Judges the words from the subcommand on, also those behind `--`, because git
/// reads flags there: `git stash list` hands them to a `git log` without the
/// `--`, and `git blame -- FILE REVISION` moves the revision ahead of it.
fn git_read_arguments(words: &[&str]) -> bool {
    let text_flags = git_text_flags(words);
    let mut arguments = words.iter().copied().enumerate();
    while let Some((index, argument)) = arguments.next() {
        if matches!(argument, "-n" | "--max-count") {
            if !arguments.next().is_some_and(|(_, count)| decimal(count)) {
                return false;
            }
        } else if argument.starts_with('-')
            && argument != END_OF_FLAGS
            && !git_text_values(words).any(|value| value == index + 1)
            && !GIT_READ_FLAGS.contains(&argument)
            && !git_read_value_flag(argument)
            && !GIT_GLUED_FLAGS.iter().chain(text_flags).any(|flag| {
                argument
                    .strip_prefix(flag)
                    .is_some_and(|value| !value.is_empty())
            })
            && !argument.strip_prefix('-').is_some_and(decimal)
            && !argument.strip_prefix("--max-count=").is_some_and(decimal)
        {
            return false;
        }
    }
    true
}

fn git_read_value_flag(argument: &str) -> bool {
    GIT_READ_VALUE_FLAGS.iter().any(|flag| {
        argument
            .strip_prefix(flag)
            .is_some_and(|value| !verifies_signatures(flag, value))
    })
}

/// Whether git verifies signatures to print them or to sort by them.
fn verifies_signatures(flag: &str, value: &str) -> bool {
    if flag == GIT_SORT_FLAG {
        return value.contains(GIT_SIGNATURE_FIELD);
    }
    GIT_FORMAT_FLAGS.contains(&flag)
        && value.split('%').skip(1).any(|field| {
            let field = field.trim_start_matches(GIT_FIELD_PREFIXES);
            field.starts_with(GIT_SIGNATURE_PLACEHOLDER) || field.starts_with(GIT_SIGNATURE_FIELD)
        })
}

pub(crate) fn decimal(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether a word holds the short `flag` together with a value or other flags.
fn attaches(arguments: &[&str], flag: &str) -> bool {
    arguments
        .iter()
        .any(|argument| *argument != flag && hides_in_cluster(argument, flag))
}

/// Whether git reads a file that no word of its own names.
fn git_hides_a_file(arguments: &[&str]) -> bool {
    let Some((subcommand, arguments)) = arguments.split_first() else {
        return false;
    };
    let Some((_, file, valued)) = GIT_FILE_FLAGS.iter().find(|(name, ..)| name == subcommand)
    else {
        return false;
    };
    let mut words = arguments.iter();
    while let Some(word) = words.next() {
        let flag = word
            .strip_prefix('-')
            .filter(|cluster| !cluster.starts_with('-'))
            .unwrap_or_default()
            .trim_start_matches(|letter| letter != *file && !valued.contains(letter));
        if flag.len() == 1 {
            // It takes the next word, whatever that looks like.
            words.next();
        } else if flag.starts_with(*file) {
            return true;
        }
    }
    false
}

/// Whether a command only reads, and only where reading needs no approval:
/// every directory it may run in and every path it opens there resolves
/// inside one of `roots`. Git runs only in the repository's own checkouts,
/// whose config is the project's.
pub(crate) fn confined_read(
    scope: &ShellCommandScope,
    globs: &[Option<&str>],
    reads: &[&str],
    incoming: &BashCwdSet,
    home: Option<&str>,
    roots: &ReadRoots,
) -> bool {
    let BashCwdSet::Known(directories) = incoming else {
        return false;
    };
    let admits = |path: &Path| !unfollowed(path) && roots.admits(path);
    !directories.is_empty()
        && verdict(scope, globs, |executable, arguments| {
            only_reads_with_home(executable, arguments, home)
        })
        .is_ok()
        && directories.iter().all(|directory| {
            admits(directory)
                && command_paths(scope, globs, reads, directory).is_ok_and(|opened| {
                    opened.paths.iter().all(|path| admits(path))
                        && opened
                            .git_folder
                            .is_none_or(|folder| roots.admits_git(&folder))
                })
        })
}

/// What a command opens when it runs.
#[derive(Debug, PartialEq, Eq)]
struct CommandPaths {
    /// The folders Bash lists to expand its globs.
    listed: Vec<PathBuf>,
    paths: Vec<PathBuf>,
    /// Where git looks for the repository it reads.
    git_folder: Option<PathBuf>,
}

/// What a command that only reads opens when it runs in `workdir`, or why
/// that cannot be told.
///
/// Most words are not paths at all, and they need no special case: a flag or
/// a revision joins the workdir and names a file there that does not exist.
fn command_paths(
    scope: &ShellCommandScope,
    globs: &[Option<&str>],
    reads: &[&str],
    workdir: &Path,
) -> Result<CommandPaths, String> {
    let untold_command = || untold(&scope.source);
    let executable = scope.executable.as_str();
    let arguments = reviewed_arguments(scope, globs).ok_or_else(untold_command)?;
    let mut paths = reads
        .iter()
        .map(|path| named_path(path, workdir))
        .collect::<Result<Vec<_>, _>>()?;
    let mut text = text_arguments(executable, &arguments, globs);
    let mut git_folder = None;
    match executable {
        CD => paths.push(cd_target(&arguments, workdir).ok_or_else(untold_command)?),
        FIND if arguments
            .iter()
            .take_while(|word| word.starts_with('-'))
            .any(|word| hides_in_cluster(word, FIND_START_FLAG)) =>
        {
            return Err(untold_command());
        }
        GIT => {
            let (moves, rest) = read_git_globals(&arguments)
                .filter(|(_, rest)| !git_hides_a_file(rest))
                .ok_or_else(untold_command)?;
            // Git moves by the folders on disk, unlike a `cd`.
            let folder = moves
                .into_iter()
                .try_fold(workdir.to_path_buf(), |folder, moved| {
                    named_path(moved, &folder)
                })?;
            let globals = arguments.len() - rest.len();
            text.extend(0..globals);
            for index in git_text_values(rest) {
                let file = match (rest[0], rest[index - 1]) {
                    // Git 2.20 can take the value for a file to compare.
                    ("diff", _) => Some(rest[index]),
                    // `LINES:FILE`, but the lines can hold a colon too.
                    ("log", "-L") => rest[index].split_once(':').map(|(_, file)| file),
                    _ => None,
                };
                paths.extend(argument_paths(file.as_slice(), &[], &folder)?);
                text.push(globals + index);
            }
            if let ["remote", ..] = rest {
                paths.push(folder.join(GIT_SETTINGS));
            }
            git_folder = Some(folder);
        }
        _ => {}
    }
    // Bash expands a glob where it runs, not where git does.
    let folder = git_folder.as_deref().unwrap_or(workdir);
    let mut listed = Vec::new();
    for (index, pattern) in globs.iter().enumerate() {
        let Some(pattern) = pattern else { continue };
        let expansion = expand_glob(pattern, workdir).ok_or_else(|| untold(pattern))?;
        listed.extend(expansion.listed);
        // It passes the pattern itself where nothing matches.
        if !expansion.matches.is_empty() {
            text.push(index);
        }
        for name in expansion.matches {
            paths.push(named_path(name, folder)?);
        }
    }
    paths.extend(argument_paths(&arguments, &text, folder)?);
    if leaves_its_folders(executable, &arguments)
        && (!names_its_start(executable, &arguments, globs)
            || paths.iter().any(|path| path.is_dir()))
    {
        return Err(format!("`{}` {LEAVING_REFUSAL}", scope.source));
    }
    Ok(CommandPaths {
        listed,
        paths,
        git_folder,
    })
}

fn untold(word: &str) -> String {
    format!("Caudra can't tell which files `{word}` opens. {SPELL_OUT}")
}

/// Where a `cd` leaves the shell, or `None` when the command does not say.
fn cd_target(arguments: &[&str], current: &Path) -> Option<PathBuf> {
    // No operand is `$HOME`, and two is the substitution form `cd old new`.
    let ([target] | ["--", target]) = arguments else {
        return None;
    };
    let folder = logical_path(current, target);
    let named = current.join(target);
    let climbs = named.components().any(|step| step == Component::ParentDir);
    let told = !climbs || climbs_to(&folder, &named, current);
    (told && !target.starts_with(['-', HOME_PREFIX])).then_some(folder)
}

/// Whether `named`, which leads up from `current` with `..`, surely leads to
/// `folder`, where its text does. Bash takes `..` out of the text, but follows
/// the links where a folder in front of one is missing. From then on it knows
/// the folder it is in by its real path, so `current` has to be one. Where
/// neither leads anywhere, Bash stays in `current`.
fn climbs_to(folder: &Path, named: &Path, current: &Path) -> bool {
    let on_disk = |path: &Path| path.canonicalize().map_err(|error| error.kind());
    canonicalize_clean(current) == current
        && entered_process(named).is_none()
        && on_disk(named) == on_disk(folder)
}

/// The paths every argument but the `text` ones can name.
fn argument_paths(
    arguments: &[&str],
    text: &[usize],
    workdir: &Path,
) -> Result<Vec<PathBuf>, String> {
    let mut paths = Vec::new();
    for (index, argument) in arguments.iter().enumerate() {
        if text.contains(&index) {
            continue;
        }
        for part in argument_parts(argument) {
            paths.push(named_path(part, workdir)?);
        }
        paths.extend(names_with_separators(argument, workdir));
    }
    Ok(paths)
}

/// The arguments a command takes as text rather than as paths: what `echo`,
/// `printf`, and `tr` print or translate, the variables and options `unset`
/// and `set` name, the pattern grep or ripgrep looks for, the filter of `jq`,
/// what `find` compares with, and a value a flag takes from the next word. A
/// value that names a file is never among them, because no grammar here lists a
/// flag taking one. A `sed` script needs no place here: the only ones admitted
/// are line numbers. Where a `cd` leads is for `cd_target` to tell.
fn text_arguments(executable: &str, arguments: &[&str], globs: &[Option<&str>]) -> Vec<usize> {
    if matches!(executable, CD | ECHO | PRINTF | TR | UNSET | SET) {
        return (0..arguments.len()).collect();
    }
    if executable == FIND {
        return (1..arguments.len())
            .filter(|&index| FIND_TEXT_TESTS.contains(&arguments[index - 1]))
            .collect();
    }
    let Some(parsed) = told_words(executable, arguments, globs) else {
        return Vec::new();
    };
    // Programs that follow POSIX read no flags behind the first operand, so
    // each word there names a file.
    let values = parsed.values.iter().copied();
    let mut text: Vec<_> = values
        .filter(|&value| executable == RG || parsed.precedes_operands(value))
        .collect();
    if executable == JQ || (matches!(executable, GREP | RG) && !parsed.has(PATTERN_SOURCES)) {
        text.extend(parsed.operands.first());
    }
    text
}

/// The parts of an argument that can each name a path. A flag carrying an
/// attached value hides a second operand, and `--file=/etc/passwd` reads it
/// just as surely as a bare path would. A revision can carry a path after `:`,
/// but a URL's `//` is not a root: as a path, `https://host/x` lies under a
/// directory named `https:`.
fn argument_parts(argument: &str) -> impl Iterator<Item = &str> {
    argument.split('=').flat_map(|value| {
        let whole = url_shaped(value);
        value.split(move |letter| letter == ':' && !whole)
    })
}

/// The files whose own name holds what `argument_parts` splits at. An argument
/// can name one as a whole or after any of its parts.
fn names_with_separators(argument: &str, workdir: &Path) -> impl Iterator<Item = PathBuf> {
    iter::once(argument)
        .chain(
            argument
                .match_indices(PART_SEPARATORS)
                .map(|(separator, _)| &argument[separator + 1..]),
        )
        .filter(|name| name.contains(PART_SEPARATORS))
        .map(|name| workdir.join(name))
        .filter(|path| path.symlink_metadata().is_ok() || unfollowed(path))
}

/// Whether a word starts with a URL scheme and `://`.
fn url_shaped(word: &str) -> bool {
    word.split_once(URL_SCHEME_END).is_some_and(|(scheme, _)| {
        scheme.starts_with(|first: char| first.is_ascii_alphabetic())
            && scheme.chars().all(|letter| {
                letter.is_ascii_alphanumeric() || URL_SCHEME_PUNCTUATION.contains(letter)
            })
    })
}

/// The words the shell will pass, or `None` when any of them is not knowable
/// from the source and nothing can be concluded about the line.
///
/// An expansion, a glob, or a brace stands for text that is not in the command,
/// so a rule reading that text is answering about something else.
pub(crate) fn literal_arguments(scope: &ShellCommandScope) -> Option<Vec<&str>> {
    reviewed_arguments(scope, &[])
}

/// `literal_arguments`, with each safe glob standing as its own pattern.
fn reviewed_arguments<'a>(
    scope: &'a ShellCommandScope,
    globs: &[Option<&'a str>],
) -> Option<Vec<&'a str>> {
    scope
        .arguments
        .as_ref()?
        .iter()
        .enumerate()
        .map(|(index, word)| match word {
            ShellWord::Literal(text) => Some(text.as_str()),
            ShellWord::Undecodable => glob_at(globs, index),
        })
        .collect()
}

fn glob_at<'a>(globs: &[Option<&'a str>], index: usize) -> Option<&'a str> {
    globs.get(index).copied().flatten()
}

/// Where a word points from `workdir`, but for the two forms resolution cannot
/// be trusted to judge.
///
/// `join` treats `~` as an ordinary component, so `~/.ssh/id_rsa` would resolve
/// to a file inside the project that happens not to exist and pass. A `..`
/// climbing out of a path that does not exist has nothing to canonicalize
/// against, so it is only judged where what it climbs out of exists.
///
/// An absolute path has neither problem and is left to resolution: `join`
/// replaces the base with it, and a path inside the project is inside the
/// project however it was spelled. Text cannot see through a symlink either,
/// so whoever judges the path has to resolve it.
fn named_path(word: impl AsRef<Path>, workdir: &Path) -> Result<PathBuf, String> {
    let word = word.as_ref();
    let components: Vec<Component> = word.components().collect();
    let climbs_out_of_nothing = components
        .iter()
        .rposition(|component| *component == Component::ParentDir)
        .is_some_and(|last| {
            !workdir
                .join(components[..=last].iter().collect::<PathBuf>())
                .exists()
        });
    let text = word.to_string_lossy();
    if text.starts_with(HOME_PREFIX) || climbs_out_of_nothing {
        Err(untold(&text))
    } else {
        Ok(workdir.join(word))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use std::env;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::{fs::symlink, net::UnixListener};
    use std::path::{Path, PathBuf};
    #[cfg(target_os = "linux")]
    use std::process::Command;
    use std::sync::Arc;

    #[cfg(unix)]
    use super::DEVICE_REFUSAL;
    #[cfg(target_os = "linux")]
    use super::UNFOLLOWED_REFUSAL;
    use super::{
        CODE_TOOL, CONTROL_FLOW_REFUSAL, CommandPaths, DYNAMIC_REFUSAL, FILE_TOOLS, FIND, GIT,
        JQ_FILTER_REFUSAL, LEAVING_REFUSAL, NotRead, NotReadOnly, PS_REFUSAL, REDIRECT_REFUSAL,
        REFUSAL_LEAD, REPOSITORY_REFUSAL, RG, ReadRoots, SED, SPELL_OUT, UNPARSED_REFUSAL,
        WEB_TOOL, WORD_REFUSAL, WRAPPER_REFUSAL, check_commands, command_paths, confined_read,
        is_read_only, refusal, scope_is_read_only, shell_read_only_verdict, untold,
    };
    use crate::pattern_analysis::shell_facts;
    use caudra_agent::permissions::PermissionManager;
    use caudra_agent::projects::client_space;
    use caudra_config::PermissionsConfig;
    use caudra_config::spaces::SpaceContext;
    use caudra_storage::StateDir;
    use caudra_storage::sessions::SessionDatabase;
    use tempfile::TempDir;
    use test_case::test_case;
    use workcell::shell::bash::{
        BashCommandContexts, BashContextAssumptions, BashProgram, parse_bash,
    };
    use workcell::shell::{ShellCommandAnalysis, ShellCommandScope, ShellWord};

    const HOME: &str = "/home/dev";
    const PROJECT: &str = "/home/dev/project";
    #[cfg(target_os = "linux")]
    const LONGEST_PATH: usize = 4096;
    #[cfg(target_os = "linux")]
    const LONGEST_NAME: usize = 255;
    #[cfg(target_os = "linux")]
    const DEEP_LEVELS: usize = 17;
    const DENIAL_IS_LOAD_BEARING: &str = "a denied flag must keep disqualifying its command";
    const COMMAND_SEPARATOR: &str = " && ";
    const NOTES: &str = "notes.md";
    const OPEN: &str = "open";
    const CLOSED: &str = "closed";
    const CLOSED_NOTE: &str = "needle of another space";
    const CLOSED_REFUSAL: &str = "is not open to the agents of this space";
    const HOLDS_CLOSED_REFUSAL: &str =
        "holds a folder that is not open to the agents of this space; search a narrower one";

    #[test_case("git diff HEAD~1", Ok(()); "unquoted_revision")]
    #[test_case("cat ~dev/notes.md", Err(NotReadOnly::UndecodableWord); "another_accounts_home")]
    #[test_case("git diff 'HEAD~1'", Ok(()); "single_quoted_revision")]
    #[test_case("git diff \"HEAD~1\"", Ok(()); "double_quoted_revision")]
    #[test_case("find . -name *.rs", Err(NotReadOnly::UndecodableWord); "unquoted_glob")]
    #[test_case("find . -name '*.rs'", Ok(()); "quoted_glob")]
    #[test_case("rg a.*b src", Err(NotReadOnly::UndecodableWord); "unquoted_pattern")]
    #[test_case("rg 'a.*b' src", Ok(()); "quoted_pattern")]
    #[test_case("cat $HOME", Err(NotReadOnly::UndecodableWord); "expansion")]
    #[test_case("/bin/cat $HOME", Err(NotReadOnly::SourceMismatch); "source_mismatch_precedes_decoding")]
    #[test_case("/bin/cat notes.md", Err(NotReadOnly::SourceMismatch); "qualified_executable")]
    #[test_case("'cat' notes.md", Err(NotReadOnly::SourceMismatch); "quoted_executable")]
    #[test_case("od a b", Err(NotReadOnly::UnknownCommand); "unknown_reader")]
    #[test_case("touch notes.md", Err(NotReadOnly::UnknownCommand); "unknown_writer")]
    #[test_case("env git status", Err(NotReadOnly::UnknownCommand); "environment_wrapper")]
    #[test_case("command git status", Err(NotReadOnly::UnsupportedInvocation); "command_wrapper")]
    #[test_case("bash -c 'git status'", Err(NotReadOnly::UnknownCommand); "shell_wrapper")]
    #[test_case("git push origin main", Err(NotReadOnly::UnsupportedInvocation); "writing_subcommand")]
    #[test_case("git clean -n", Err(NotReadOnly::UnsupportedInvocation); "unsupported_dry_run")]
    #[test_case("git", Err(NotReadOnly::UnsupportedInvocation); "missing_subcommand")]
    #[test_case("git log -n nope", Err(NotReadOnly::UnsupportedInvocation); "invalid_count_operand")]
    #[test_case("printf", Err(NotReadOnly::UnsupportedInvocation); "missing_format")]
    #[test_case("printf 'x%n' NAME", Err(NotReadOnly::UnsupportedInvocation); "a_format_that_sets_a_variable")]
    #[test_case("printf '%%%n' NAME", Err(NotReadOnly::UnsupportedInvocation); "a_format_that_sets_a_variable_behind_a_percent_sign")]
    #[test_case(r"printf '%%n\n'", Ok(()); "a_percent_sign_before_a_letter")]
    #[test_case(r"printf '100%% now\n'", Ok(()); "a_percent_sign_before_a_word")]
    #[test_case(r"printf '%d%% no errors\n' 100", Ok(()); "a_percentage_before_a_word")]
    #[test_case("sed 's/a/b/' notes.md", Err(NotReadOnly::UnsupportedInvocation); "unsupported_script")]
    #[test_case("sed -i 's/a/b/' notes.md", Err(NotReadOnly::UnsupportedInvocation); "writing_script")]
    #[test_case("find . -delete", Err(NotReadOnly::UnsupportedInvocation); "denied_delete")]
    #[test_case("rg --follow needle", Err(NotReadOnly::UnsupportedInvocation); "denied_nonwriting_flag")]
    #[test_case("git status --short", Ok(()); "read_only_git")]
    #[test_case("git log -1 --format='%h %ci'", Ok(()); "git_log_format")]
    #[test_case("git log --date=short --since=2.weeks", Ok(()); "git_log_date_window")]
    #[test_case("git log --pretty --abbrev-commit --follow -- notes.md", Ok(()); "git_log_pretty_follow")]
    #[test_case("git log --pretty='format:%G?'", Err(NotReadOnly::UnsupportedInvocation); "git_signature_placeholder_runs_gpg")]
    #[test_case("git log --format=%GS", Err(NotReadOnly::UnsupportedInvocation); "git_signer_placeholder_runs_gpg")]
    #[test_case("git log --format=%-GS", Err(NotReadOnly::UnsupportedInvocation); "git_signer_without_an_empty_line_runs_gpg")]
    #[test_case("git log '--format=%h% G?'", Err(NotReadOnly::UnsupportedInvocation); "git_signature_behind_a_space_runs_gpg")]
    #[test_case("git log --show-signature", Err(NotReadOnly::UnsupportedInvocation); "git_show_signature_runs_gpg")]
    #[test_case("git for-each-ref '--format=%(if)%(signature:grade)%(then)x%(end)'", Err(NotReadOnly::UnsupportedInvocation); "git_signature_field_runs_gpg")]
    #[test_case("git for-each-ref '--format=%(*signature)'", Err(NotReadOnly::UnsupportedInvocation); "git_signature_field_behind_a_tag_runs_gpg")]
    #[test_case("git for-each-ref --sort=-version:signature:key", Err(NotReadOnly::UnsupportedInvocation); "git_sort_by_a_signature_runs_gpg")]
    #[test_case("git for-each-ref '--format=%(contents:signature)' --sort=-creatordate", Ok(()); "git_text_of_a_signature")]
    #[test_case("git log --format '%h'", Err(NotReadOnly::UnsupportedInvocation); "git_detached_format_value")]
    #[test_case("git diff --ext-diff", Err(NotReadOnly::UnsupportedInvocation); "git_external_diff")]
    #[test_case("git stash list -- --output=.git/config", Err(NotReadOnly::UnsupportedInvocation); "git_stash_writing_from_behind_two_dashes")]
    #[test_case("git stash list -- -O../patterns -p", Err(NotReadOnly::UnsupportedInvocation); "git_stash_reading_from_behind_two_dashes")]
    #[test_case("git blame -- notes.md --output=.git/config", Err(NotReadOnly::UnsupportedInvocation); "git_blame_writing_from_behind_two_dashes")]
    #[test_case("git rev-list --stdin", Err(NotReadOnly::UnsupportedInvocation); "git_reading_flags_from_its_input")]
    #[test_case("git log -- ./-x", Ok(()); "a_path_that_starts_with_a_dash")]
    #[test_case("git cat-file HEAD:notes.md --textconv", Err(NotReadOnly::UnsupportedInvocation); "git_textconv_behind_the_object")]
    #[test_case("grep -n -- --flag src", Ok(()); "a_pattern_behind_two_dashes")]
    #[test_case("grep --context 3 needle src", Err(NotReadOnly::UnsupportedInvocation); "grep_with_a_value_that_may_be_the_pattern")]
    #[test_case("grep --label -- -R needle src", Err(NotReadOnly::UnsupportedInvocation); "grep_following_links_behind_a_label")]
    #[test_case("du --exclude -- -L src", Err(NotReadOnly::UnsupportedInvocation); "du_following_links_behind_a_pattern")]
    #[test_case("uniq notes.md -c", Err(NotReadOnly::UnsupportedInvocation); "uniq_that_may_write_what_follows_its_file")]
    #[test_case("df --sync", Err(NotReadOnly::UnsupportedInvocation); "df_that_writes_to_the_disks_first")]
    #[test_case("cat notes.md > out.txt", Ok(()); "redirect_is_not_a_scope_fact")]
    #[test_case("cat .env", Ok(()); "protected_path_is_not_a_scope_fact")]
    #[test_case("cat /etc/shadow", Ok(()); "confinement_is_not_a_scope_fact")]
    #[test_case("ls -la src/*", Ok(()); "a_glob_listing")]
    #[test_case("echo src/*", Err(NotReadOnly::UndecodableWord); "echo_prints_the_names_a_glob_matches")]
    #[test_case("rg needle src/*", Ok(()); "a_glob_after_the_search_pattern")]
    #[test_case("grep -n needle src/*", Ok(()); "a_glob_after_the_grep_pattern")]
    #[test_case("rg -n src/* notes.md", Err(NotReadOnly::UndecodableWord); "a_glob_that_could_be_the_search_pattern")]
    #[test_case("git log -- src/*", Ok(()); "a_glob_pathspec")]
    #[test_case("git log src/*", Err(NotReadOnly::UndecodableWord); "a_glob_that_could_be_a_revision")]
    #[test_case("find src/* -name x", Err(NotReadOnly::UndecodableWord); "a_glob_for_a_reader_with_an_expression")]
    fn parsed_scope_verdicts(command: &str, expected: Result<(), NotReadOnly>) {
        assert_eq!(parsed_verdict(command), expected);
    }

    #[test_case("touch notes.md", Some(FILE_TOOLS); "an_unknown_command")]
    #[test_case("curl https://example.com", Some(WEB_TOOL); "a_url_reader")]
    #[test_case("awk '{print $1}' notes.md", Some(CODE_TOOL); "awk")]
    #[test_case("python3 -c 'print(1)'", Some(CODE_TOOL); "inline_python")]
    #[test_case("git push origin main", Some(FILE_TOOLS); "a_writing_subcommand")]
    #[test_case("git status > status.txt", Some(REDIRECT_REFUSAL); "an_output_redirect")]
    #[test_case("cat $(ls)", Some(DYNAMIC_REFUSAL); "a_command_substitution")]
    #[test_case("ls | xargs cat", Some(WRAPPER_REFUSAL); "xargs")]
    #[test_case("cat notes.md && git log", None; "a_read")]
    #[test_case("git stash list -- --output=.git/config", Some(FILE_TOOLS); "git_writing_from_behind_two_dashes")]
    #[test_case("test -f notes.md", None; "test")]
    #[test_case("[ -f notes.md ]", None; "a_bracket_test")]
    #[test_case("printf '%s' notes", None; "printf")]
    #[test_case("test -v 'a[$(id)]'", Some(UNPARSED_REFUSAL); "a_test_that_evaluates")]
    #[test_case("let n=1", Some(UNPARSED_REFUSAL); "let")]
    #[test_case("find . -exec rm x ';'", Some(WRAPPER_REFUSAL); "find_exec")]
    #[test_case("find . -exec rm {} +", Some(WRAPPER_REFUSAL); "find_exec_on_each_match")]
    #[test_case("rg --pre cat x", Some(WRAPPER_REFUSAL); "rg_pre")]
    #[test_case("timeout 5 cat notes.md", Some(FILE_TOOLS); "a_runner")]
    #[test_case("jq env a.json", Some(JQ_FILTER_REFUSAL); "a_filter_that_reads_more_than_its_input")]
    #[test_case("jq .a[] a.json", Some(WORD_REFUSAL); "a_filter_without_quotes")]
    fn a_refusal_says_why(command: &str, reason: Option<&str>) {
        let refusal = refusal_of(command);
        match reason {
            Some(reason) => {
                let refusal = refusal.expect("a refusal");
                assert!(refusal.starts_with(REFUSAL_LEAD), "{refusal}");
                assert!(refusal.contains(reason), "{refusal}");
            }
            None => assert_eq!(refusal, None),
        }
    }

    fn refusal_of(command: &str) -> Option<String> {
        let program = parse_bash(command).unwrap();
        let contexts = assumed_contexts(&program, Path::new(PROJECT));
        refusal(&shell_facts(&program, &contexts), Some(HOME))
    }

    fn parsed_verdict(command: &str) -> Result<(), NotReadOnly> {
        let program = parse_bash(command).unwrap();
        let contexts = program.command_contexts(Path::new(PROJECT));
        let facts = shell_facts(&program, &contexts);
        let [command] = facts.commands.as_slice() else {
            panic!("expected one command, got {}", facts.commands.len());
        };
        let verdict = shell_read_only_verdict(&command.scope, &command.globs);
        assert_eq!(
            scope_is_read_only(&command.scope, &command.globs),
            verdict.is_ok()
        );
        verdict
    }

    #[test_case("python --version", Ok(()); "python")]
    #[test_case("python3 -V", Ok(()); "python3")]
    #[test_case("python3.12 --version", Ok(()); "versioned_python")]
    #[test_case("node -v", Ok(()); "node")]
    #[test_case("npm --version", Ok(()); "npm")]
    #[test_case("pnpm -v", Ok(()); "pnpm")]
    #[test_case("yarn -v", Ok(()); "yarn")]
    #[test_case("deno --version", Ok(()); "deno")]
    #[test_case("bun --version", Ok(()); "bun")]
    #[test_case("cargo -V", Ok(()); "cargo")]
    #[test_case("rustc --version", Ok(()); "rustc")]
    #[test_case("rustup -V", Ok(()); "rustup")]
    #[test_case("go version", Ok(()); "go")]
    #[test_case("java -version", Ok(()); "java")]
    #[test_case("ruby --version", Ok(()); "ruby")]
    #[test_case("perl -v", Ok(()); "perl")]
    #[test_case("gcc --version", Ok(()); "gcc")]
    #[test_case("clang --version", Ok(()); "clang")]
    #[test_case("make --version", Ok(()); "make")]
    #[test_case("cmake --version", Ok(()); "cmake")]
    #[test_case("git --version", Ok(()); "git")]
    #[test_case("just --version", Ok(()); "just")]
    #[test_case("rg --version", Ok(()); "ripgrep")]
    #[test_case("jq --version", Ok(()); "jq")]
    #[test_case("uv --version", Ok(()); "uv")]
    #[test_case("pip --version", Ok(()); "pip")]
    #[test_case("pip3 --version", Ok(()); "pip3")]
    #[test_case("nix --version", Ok(()); "nix")]
    #[test_case("docker --version", Ok(()); "docker")]
    #[test_case("python3 -v", Err(NotReadOnly::UnknownCommand); "python_verbose_repl")]
    #[test_case("ruby -v", Err(NotReadOnly::UnknownCommand); "ruby_reading_stdin")]
    #[test_case("go --version", Err(NotReadOnly::UnknownCommand); "another_tools_flag")]
    #[test_case("./python3 --version", Err(NotReadOnly::SourceMismatch); "qualified_interpreter")]
    #[test_case("python3 --version script.py", Err(NotReadOnly::UnknownCommand); "an_extra_operand")]
    #[test_case("cargo --version --verbose", Err(NotReadOnly::UnknownCommand); "an_extra_flag")]
    #[test_case("git --version --build-options", Err(NotReadOnly::UnsupportedInvocation); "an_extra_flag_to_a_known_reader")]
    fn version_probes_are_read_only(command: &str, expected: Result<(), NotReadOnly>) {
        assert_eq!(parsed_verdict(command), expected);
    }

    #[test_case("command -v rg", Ok(()); "command_lookup")]
    #[test_case("command -V rg cargo", Ok(()); "described_lookup_of_several_names")]
    #[test_case("type rg", Ok(()); "type_lookup")]
    #[test_case("type -t rg", Ok(()); "type_kind")]
    #[test_case("type -a -P rg", Ok(()); "type_separate_flags")]
    #[test_case("type -ap rg", Ok(()); "type_clustered_flags")]
    #[test_case("command rg --version", Err(NotReadOnly::UnsupportedInvocation); "command_running_a_command")]
    #[test_case("command -p rg", Err(NotReadOnly::UnsupportedInvocation); "command_with_the_default_path")]
    #[test_case("command -v", Err(NotReadOnly::UnsupportedInvocation); "a_lookup_without_a_name")]
    #[test_case("command -v -p", Err(NotReadOnly::UnsupportedInvocation); "a_flag_where_a_name_belongs")]
    #[test_case("type -x rg", Err(NotReadOnly::UnsupportedInvocation); "an_unknown_type_flag")]
    #[test_case("type", Err(NotReadOnly::UnsupportedInvocation); "type_without_a_name")]
    #[test_case("command -v $TOOL", Err(NotReadOnly::UndecodableWord); "a_name_that_is_not_literal")]
    #[test_case("/usr/bin/command -v rg", Err(NotReadOnly::SourceMismatch); "a_qualified_lookup")]
    fn name_lookups_are_read_only(command: &str, expected: Result<(), NotReadOnly>) {
        assert_eq!(parsed_verdict(command), expected);
    }

    #[test_case("ps -ef" => true; "every_process")]
    #[test_case("ps -efww --forest" => true; "every_process_as_a_tree")]
    #[test_case("ps -ejH" => true; "every_process_with_its_session")]
    #[test_case("ps -eo pid,etime,args --sort=-%cpu" => true; "some_columns_of_every_process")]
    #[test_case("ps -e -o pid,etime" => true; "such_columns_behind_a_flag_of_their_own")]
    #[test_case("ps -p 12 -o etime=" => true; "a_column_of_one_process")]
    #[test_case("ps -u dev -o pid,etime" => true; "some_columns_of_a_users_processes")]
    #[test_case("ps --ppid 12 -o pid,etime" => true; "some_columns_of_child_processes")]
    #[test_case("ps -C flask -o pid,etime" => true; "some_columns_of_a_command")]
    #[test_case("ps -o pid,etime 12" => true; "some_columns_ahead_of_a_process")]
    #[test_case("ps axo pid,etime" => true; "columns_behind_bsd_flags")]
    #[test_case("ps ax -o pid,etime" => true; "columns_beside_bsd_flags")]
    #[test_case("ps -axo pid,etime" => true; "columns_behind_bsd_flags_with_a_dash")]
    #[test_case("ps aux --sort -%mem" => true; "a_column_to_sort_by")]
    #[test_case("ps e" => false; "environments")]
    #[test_case("ps auxe" => false; "environments_of_every_process")]
    #[test_case("ps ax e" => false; "environments_behind_bsd_flags")]
    #[test_case("ps axE" => false; "environments_on_macos")]
    #[test_case("ps -E" => false; "environments_on_macos_with_a_dash")]
    #[test_case("ps -ef e" => false; "environments_beside_unix_flags")]
    #[test_case("ps axo pid,args e" => false; "environments_behind_a_list_of_columns")]
    #[test_case("ps -C axo axe" => false; "environments_behind_the_name_of_a_command")]
    #[test_case("ps O -p e" => false; "environments_behind_a_flag_taken_for_columns")]
    #[test_case("ps k -cls e" => false; "environments_behind_a_flag_taken_for_a_sort_key")]
    #[test_case("ps O -o -C -u sess" => false; "environments_far_behind_such_a_flag")]
    #[test_case("ps axo -o sess" => false; "environments_behind_a_flag_taken_for_a_list")]
    #[test_case("ps -DC -u sess" => false; "environments_behind_a_flag_in_a_date_format")]
    #[test_case("ps -axe" => false; "bsd_flags_with_a_dash")]
    #[test_case("ps -ef -o args" => false; "two_sets_of_columns")]
    #[test_case("ps -efo args" => false; "two_sets_of_columns_in_one_word")]
    #[test_case("ps -eu" => false; "a_flag_without_its_user")]
    #[test_case("ps -uxe" => false; "a_flag_with_an_unknown_user")]
    #[test_case("ps -u -e" => false; "a_flag_that_takes_another_for_a_user")]
    #[test_case("ps -e --cols 500" => false; "every_process_beside_an_unknown_flag")]
    fn ps_is_read_only_without_environments(command: &str) -> bool {
        parsed_verdict(command).is_ok()
    }

    #[test_case(None; "unenumerated_arguments")]
    #[test_case(Some(vec![ShellWord::Undecodable]); "undecodable_argument")]
    fn unavailable_words_have_a_decoding_reason(arguments: Option<Vec<ShellWord>>) {
        assert_eq!(
            shell_read_only_verdict(&scope("pwd", arguments), &[]),
            Err(NotReadOnly::UndecodableWord)
        );
    }

    fn confined_reads(
        analysis: &ShellCommandAnalysis,
        workdir: &Path,
        project: &Path,
    ) -> Vec<bool> {
        confined_reads_in(analysis, workdir, &ReadRoots::project(project))
    }

    fn confined_reads_in(
        analysis: &ShellCommandAnalysis,
        workdir: &Path,
        roots: &ReadRoots,
    ) -> Vec<bool> {
        let source = analysis
            .scopes
            .iter()
            .map(|scope| scope.source.as_str())
            .collect::<Vec<_>>()
            .join(COMMAND_SEPARATOR);
        let program = parse_bash(&source).expect("program");
        let contexts = assumed_contexts(&program, workdir);
        analysis
            .scopes
            .iter()
            .map(|scope| {
                contexts
                    .commands
                    .iter()
                    .find(|context| {
                        program.nodes()[context.command.0].span.start == scope.start_byte
                    })
                    .is_some_and(|context| {
                        confined_read(scope, &[], &[], &context.incoming, Some(HOME), roots)
                    })
            })
            .collect()
    }

    fn assumed_contexts(program: &BashProgram, workdir: &Path) -> BashCommandContexts {
        program.command_contexts_with_assumptions(
            workdir,
            BashContextAssumptions {
                startup_preserves_cwd: true,
                no_aliases_functions_or_command_not_found_hook: true,
                no_traps: true,
                default_shell_options: true,
                standard_builtins: true,
                directory_variables_are_standard: true,
                cdpath_empty: true,
                lastpipe_disabled: true,
                logical_pwd_matches_initial: true,
            },
        )
    }

    /// Whether a whole line is confined, for the cases about how one command's
    /// operands resolve rather than about which command the answer lands on.
    fn line_is_confined(analysis: &ShellCommandAnalysis, workdir: &Path, project: &Path) -> bool {
        let confined = confined_reads(analysis, workdir, project);
        !confined.is_empty() && confined.iter().all(|command| *command)
    }

    /// Builds what Workcell reports for a line of plain words. Quoting and
    /// expansion are deliberately absent, because decoding them is Workcell's
    /// job now; the cases that need them are built from `ShellWord` directly.
    fn analysis(commands: &[&str]) -> ShellCommandAnalysis {
        let mut offset = 0;
        ShellCommandAnalysis {
            scopes: commands
                .iter()
                .map(|command| {
                    let mut words = command.split_whitespace();
                    let executable = words.next().unwrap_or_default();
                    let mut scope = scope(
                        executable,
                        Some(words.map(|word| ShellWord::Literal(word.into())).collect()),
                    );
                    scope.source = (*command).into();
                    scope.normalized = (*command).into();
                    scope.start_byte = offset;
                    offset += command.len() + COMMAND_SEPARATOR.len();
                    scope
                })
                .collect(),
            opaque: false,
        }
    }

    fn scope(executable: &str, arguments: Option<Vec<ShellWord>>) -> ShellCommandScope {
        ShellCommandScope {
            start_byte: 0,
            source: executable.into(),
            normalized: executable.into(),
            permission: format!("{executable} *"),
            executable: executable.into(),
            arguments,
        }
    }

    fn one(scope: ShellCommandScope) -> ShellCommandAnalysis {
        ShellCommandAnalysis {
            scopes: vec![scope],
            opaque: false,
        }
    }

    #[test_case("git log --oneline -20" => true ; "git_log")]
    #[test_case("git status --short" => true ; "git_status")]
    #[test_case("git --no-pager diff" => true ; "a_harmless_global_flag_still_finds_the_subcommand")]
    #[test_case("git rev-list --count HEAD" => true ; "git_rev_list")]
    #[test_case("git push origin main" => false ; "git_push_is_not_a_read_subcommand")]
    #[test_case("git -c core.pager=sh log" => false ; "git_dash_c_can_run_a_pager")]
    #[test_case("git -C /elsewhere log" => true ; "git_dash_big_c_is_judged_by_where_it_reads")]
    #[test_case("git -C src -c core.pager=sh log" => false ; "git_dash_c_after_a_directory")]
    #[test_case("git diff -U5 --stat=120 --word-diff -M50% HEAD~1" => true ; "git_diff_shapes")]
    #[test_case("git diff --unified=3 --diff-filter=AM --find-renames=40" => true ; "git_diff_attached_values")]
    #[test_case("git log -Sneedle -Gregex -i -E --grep=x --ancestry-path a..b" => true ; "git_log_searches")]
    #[test_case("git status -sb --untracked-files=no" => true ; "git_status_short_branch")]
    #[test_case("git ls-files --others --exclude-standard" => true ; "git_untracked_listing")]
    #[test_case("git rev-parse --short=12 HEAD" => true ; "git_short_revision_length")]
    #[test_case("git grep -n needle -- src" => true ; "git_grep")]
    #[test_case("git grep -O needle" => false ; "git_grep_opening_a_pager")]
    #[test_case("git grep -Ovim needle" => false ; "git_grep_naming_its_pager")]
    #[test_case("git grep --textconv needle" => false ; "git_grep_running_textconv")]
    #[test_case("git merge-base --is-ancestor a b" => true ; "git_merge_base")]
    #[test_case("git for-each-ref --sort=-committerdate --count=5 --format=%(refname) refs/heads" => true ; "git_for_each_ref")]
    #[test_case("git show-ref --heads" => true ; "git_show_ref")]
    #[test_case("git name-rev HEAD" => true ; "git_name_rev")]
    #[test_case("git worktree list --porcelain" => true ; "git_worktree_list")]
    #[test_case("git worktree add ../x" => false ; "git_worktree_add")]
    #[test_case("git stash list" => true ; "git_stash_list")]
    #[test_case("git stash show -p" => true ; "git_stash_show")]
    #[test_case("git stash pop" => false ; "git_stash_pop")]
    #[test_case("git cat-file -p HEAD" => true ; "git_cat_file_print")]
    #[test_case("git cat-file commit HEAD" => true ; "git_cat_file_by_type")]
    #[test_case("git cat-file --textconv HEAD:a" => false ; "git_cat_file_textconv")]
    #[test_case("git cat-file --batch" => false ; "git_cat_file_batch")]
    #[test_case("git hash-object -w f" => false ; "git_hash_object_writes")]
    #[test_case("git diff --output=patch" => false ; "git_diff_writing_a_file")]
    #[test_case("git --git-dir=/elsewhere/.git log" => false ; "attached_value_form_is_denied")]
    #[test_case("git" => false ; "git_with_no_subcommand")]
    #[test_case("rg pattern src" => true ; "ripgrep")]
    #[test_case("rg -iz pattern" => false ; "ripgrep_search_zip_inside_a_cluster")]
    #[test_case("git --no-pager diff" => true ; "a_long_flag_is_not_a_cluster")]
    #[test_case("grep -rn needle src" => true ; "grep_recursively")]
    #[test_case("grep -R needle src" => false ; "grep_dereferencing_every_symlink")]
    #[test_case("grep -Rn needle src" => false ; "grep_dereferencing_from_inside_a_cluster")]
    #[test_case("find . -name *.rs" => true ; "find_by_name")]
    #[test_case("ls -la" => true ; "ls")]
    #[test_case("cat Cargo.toml" => true ; "cat")]
    #[test_case("cd crates" => true ; "cd_moves_nothing_on_disk")]
    #[test_case("ps aux" => true ; "ps")]
    #[test_case("sort -u f" => true ; "sort_to_stdout")]
    #[test_case("sort -o out f" => false ; "sort_writing_to_a_file")]
    #[test_case("sort -uo out f" => false ; "sort_writing_from_inside_a_cluster")]
    #[test_case("sort --compress-program gzip f" => false ; "sort_running_a_program")]
    #[test_case("sort -T /etc f" => false ; "sort_writing_temporaries_elsewhere")]
    #[test_case("echo === callers ===" => true ; "echo")]
    #[test_case("printf %s-%s a b" => true ; "printf")]
    #[test_case("sed -n 1,140p f" => true ; "sed_printing_a_slice")]
    #[test_case("sed -i s/a/b/ f" => false ; "sed_in_place_writes")]
    #[test_case("sed -n 1w/tmp/x f" => false ; "sed_writing_from_inside_the_script")]
    #[test_case("awk -f script.awk" => false ; "awk_is_excluded_entirely")]
    #[test_case("rm -rf build" => false ; "rm")]
    #[test_case("cargo build" => false ; "cargo_is_not_allowlisted")]
    #[test_case("git branch -D topic" => false ; "branch_force_delete")]
    #[test_case("git branch --list -D topic" => false ; "branch_list_with_delete")]
    #[test_case("git branch topic" => false ; "branch_create")]
    #[test_case("git tag release" => false ; "tag_create")]
    #[test_case("git reflog expire --all" => false ; "reflog_expire")]
    #[test_case("git reflog delete HEAD" => false ; "reflog_delete")]
    #[test_case("git branch -a -vv" => true ; "branch_list")]
    #[test_case("git tag --list v1" => true ; "tag_list")]
    #[test_case("git reflog show -3" => true ; "reflog_show")]
    #[test_case("git diff --out=output" => false ; "git_abbreviated_output")]
    #[test_case("git show --textconv HEAD" => false ; "git_textconv_helper")]
    #[test_case("date --se=now" => false ; "date_abbreviated_set")]
    #[test_case("file -C -m magic" => false ; "file_compile")]
    #[test_case("tree -o output" => false ; "tree_output")]
    #[test_case("printf -v PATH value" => false ; "printf_assignment")]
    #[test_case("sort --out=output input" => false ; "sort_abbreviated_output")]
    #[test_case("grep --dereference-r needle ." => false ; "grep_abbreviated_follow")]
    #[test_case("grep --context=3 needle src" => true ; "grep_attached_context")]
    #[test_case("grep -- -needle src" => true ; "grep_end_of_options")]
    #[test_case("grep --devices=read needle src" => false ; "grep_reading_devices")]
    #[test_case("grep --exclude-from=list needle src" => false ; "grep_unreviewed_exclusions")]
    #[test_case("grep --file patterns needle" => false ; "grep_unreviewed_pattern_file")]
    #[test_case("wc -l Cargo.toml" => true ; "wc_counting_lines")]
    #[test_case("wc --files0-from=paths" => false ; "wc_indirect_operands")]
    #[test_case("du -sh ." => true ; "du_summarizing")]
    #[test_case("du -L ." => false ; "du_following_every_symlink")]
    #[test_case("du --exclude-from=list ." => false ; "du_unreviewed_exclusions")]
    #[test_case("du -d1 -h ." => true ; "du_glued_depth")]
    #[test_case("grep -A3 -B2 -C5 -m10 needle f" => true ; "grep_glued_counts")]
    #[test_case("grep -5 needle f" => true ; "grep_numeric_context")]
    #[test_case("grep -rnA3 needle src" => true ; "grep_count_closing_a_cluster")]
    #[test_case("grep -f patterns f" => false ; "grep_pattern_file")]
    #[test_case("grep -nf patterns f" => false ; "grep_pattern_file_inside_a_cluster")]
    #[test_case("sort -t, -k2,2n f" => true ; "sort_glued_key_and_separator")]
    #[test_case("sort --key=2 --field-separator=: f" => true ; "sort_attached_key_and_separator")]
    #[test_case("sort -t, -o out f" => false ; "sort_writing_after_a_separator")]
    #[test_case("sort -k1 -uo out f" => false ; "sort_writing_after_a_key")]
    #[test_case("uniq -c f" => true ; "uniq_counting")]
    #[test_case("uniq -f 2 f" => true ; "uniq_skipping_fields")]
    #[test_case("uniq f out" => false ; "uniq_writing_its_second_operand")]
    #[test_case("cut -d, -f1,3 f" => true ; "cut_fields")]
    #[test_case("tr -d /" => true ; "tr_deleting")]
    #[test_case("cmp -s a b" => true ; "cmp_quiet")]
    #[test_case("comm -12 a b" => true ; "comm_common_lines")]
    #[test_case("paste -sd, f" => true ; "paste_serial")]
    #[test_case("nl -ba f" => true ; "nl_numbering_every_line")]
    #[test_case("true" => true ; "true_does_nothing")]
    #[test_case("test -f f" => true ; "test_a_file")]
    #[test_case("[ -d src ]" => true ; "test_bracket")]
    #[test_case("diff -ruN a b" => true ; "diff_recursive_unified")]
    #[test_case("diff -U3 --color=always a b" => true ; "diff_context_lines")]
    #[test_case("diff -l a b" => false ; "diff_paginating_through_pr")]
    #[test_case("diff --from-file=a b" => false ; "diff_unlisted_flag")]
    #[test_case("sha256sum f" => true ; "checksum")]
    #[test_case("sha256sum -c sums" => false ; "checksum_checking_a_list")]
    #[test_case("md5sum --check sums" => false ; "checksum_checking_a_list_by_name")]
    fn single_commands_are_classified(command: &str) -> bool {
        is_read_only(&analysis(&[command]), false)
    }

    /// `find` and `rg` keep deny-lists because their expression grammars are
    /// too large to enumerate, which makes every entry load-bearing on its own.
    /// A loop over the list would pin nothing, since dropping an entry drops
    /// its case with it, so each flag is named here as a command of its own.
    #[test_case("find . -delete" ; "find_delete")]
    #[test_case("find . -exec rm x ;" ; "find_exec")]
    #[test_case("find . -execdir rm x ;" ; "find_execdir")]
    #[test_case("find . -fls listing" ; "find_file_listing")]
    #[test_case("find . -fprint listing" ; "find_file_print")]
    #[test_case("find . -fprint0 listing" ; "find_null_file_print")]
    #[test_case("find . -fprintf listing %p" ; "find_formatted_file_print")]
    #[test_case("find . -ok rm x ;" ; "find_confirmed_exec")]
    #[test_case("find . -okdir rm x ;" ; "find_confirmed_execdir")]
    #[test_case("find -L . -name x" ; "find_follow_links")]
    #[test_case("find -H . -name x" ; "find_follow_argument_links")]
    #[test_case("find . -files0-from paths" ; "find_indirect_operands")]
    #[test_case("rg --hostname-bin ./host needle" ; "ripgrep_hostname_program")]
    #[test_case("rg --pre ./run.sh needle" ; "ripgrep_preprocessor")]
    #[test_case("rg --pre-glob *.gz needle" ; "ripgrep_preprocessor_glob")]
    #[test_case("rg --search-zip needle" ; "ripgrep_search_zip")]
    #[test_case("rg --follow needle" ; "ripgrep_follow_links")]
    #[test_case("rg -L needle" ; "ripgrep_short_follow_links")]
    #[test_case("rg -z needle" ; "ripgrep_short_search_zip")]
    fn a_denied_flag_disqualifies_its_command(command: &str) {
        assert!(
            !is_read_only(&analysis(&[command]), false),
            "{DENIAL_IS_LOAD_BEARING}"
        );
    }

    #[test_case("./cat", "cat"; "relative_reader")]
    #[test_case("/usr/bin/cat", "cat"; "absolute_reader")]
    #[test_case("'cat'", "cat"; "quoted_reader")]
    #[test_case("./cd", "cd"; "relative_directory_change")]
    fn normalized_executables_do_not_prove_read_authority(source: &str, executable: &str) {
        let mut command = scope(executable, Some(vec![ShellWord::Literal(".".into())]));
        command.source = format!("{source} .");
        command.normalized = format!("{executable} .");
        let analysis = one(command);

        assert!(!is_read_only(&analysis, false));
        assert_eq!(
            confined_reads(&analysis, Path::new(PROJECT), Path::new(PROJECT)),
            vec![false]
        );
    }

    /// A line is only as safe as its worst command, and an unaccounted-for
    /// fragment makes the reviewed text describe less than the line does.
    #[test_case(&["git log", "ls"], false => true ; "every_command_observes")]
    #[test_case(&["sed -n 1,10p f", "echo ===", "grep -n y f"], false => true ; "a_read_wrapped_in_glue")]
    #[test_case(&["git log", "rm -rf build"], false => false ; "one_writer_taints_the_line")]
    #[test_case(&["git log"], true => false ; "opaque_is_never_read_only")]
    #[test_case(&[], false => false ; "no_scopes_is_never_read_only")]
    fn lines_are_classified(commands: &[&str], opaque: bool) -> bool {
        is_read_only(&analysis(commands), opaque)
    }

    /// Reading every flag is what makes these commands observers, so a word that
    /// does not mean its own text could be any of the denied ones. Plan mode
    /// gates on `is_read_only` alone, so refusing here is the only thing that
    /// stops `find . $FLAG` running while planning.
    #[test_case(GIT => false ; "git_could_be_hiding_dash_c")]
    #[test_case(RG => false ; "ripgrep_could_be_hiding_pre")]
    #[test_case(FIND => false ; "find_could_be_hiding_exec")]
    #[test_case(SED => false ; "sed_could_be_hiding_its_script")]
    #[test_case("cat" => false ; "and_a_plain_reader_would_read_something_unnamed")]
    fn an_undecodable_word_is_never_read_only(executable: &str) -> bool {
        is_read_only(
            &one(scope(executable, Some(vec![ShellWord::Undecodable]))),
            false,
        )
    }

    /// Words that were never enumerated are not words that turned out to be
    /// absent. Treating the first as the second calls an unexamined line safe.
    #[test_case(None => false ; "a_scope_whose_words_were_never_read")]
    #[test_case(Some(Vec::new()) => true ; "a_command_that_really_takes_none")]
    fn unenumerated_words_are_not_absent_words(arguments: Option<Vec<ShellWord>>) -> bool {
        is_read_only(&one(scope("pwd", arguments)), false)
    }

    #[test_case("cat notes.md" => true ; "a_relative_operand_stays_inside")]
    #[test_case("rg pattern src/deep/nested" => true ; "so_does_a_nested_one")]
    #[test_case("git log --oneline -20" => true ; "flags_are_not_paths")]
    #[test_case("git diff HEAD~1" => true ; "a_tilde_inside_a_revision_is_not_a_home_directory")]
    #[test_case("cat /home/dev/project/notes.md" => true ; "an_absolute_operand_inside_is_inside")]
    #[test_case("cat /etc/shadow" => false ; "an_absolute_operand_escapes")]
    #[test_case("cat ~/.ssh/id_rsa" => false ; "a_home_operand_escapes")]
    #[test_case("cat ../../secret" => false ; "a_parent_segment_escapes")]
    #[test_case("cat src/../../secret" => false ; "a_parent_segment_escapes_from_anywhere_in_the_path")]
    #[test_case("rg --file=/etc/passwd pattern" => false ; "an_attached_flag_value_escapes")]
    #[test_case("git diff --no-index /etc/passwd x" => false ; "no_index_needs_no_special_case")]
    #[test_case("find . -name *.rs" => true ; "a_decoded_glob_is_an_ordinary_argument")]
    #[test_case("rg a.*b src" => true ; "a_decoded_regex_is_not_a_path")]
    #[test_case("cat .env" => false ; "protected_dotenv")]
    #[test_case("cat .git/config" => false ; "protected_git_config")]
    #[test_case("cat .git/HEAD" => true ; "inert_git_metadata")]
    #[test_case("git show HEAD:.env" => false ; "protected_revision_path")]
    #[test_case("rg --file=.env needle" => false ; "protected_attached_operand")]
    #[test_case("git grep -f/etc/passwd" => false ; "a_pattern_file_attached_to_its_flag")]
    #[test_case("git grep -efoo -- src" => true ; "a_pattern_that_holds_the_letter_of_that_flag")]
    #[test_case("find . -path /etc/passwd" => true ; "a_pattern_for_find")]
    #[test_case("find . -newer /etc/passwd" => false ; "a_file_find_compares_with")]
    #[test_case("git blame -S/etc/passwd notes.md" => false ; "a_revision_file_attached_to_its_flag")]
    #[test_case("git log -S/etc/passwd" => true ; "a_searched_change_is_not_a_path")]
    #[test_case("grep -rn /api/ src" => true ; "a_grep_pattern_is_not_a_path")]
    #[test_case("rg -n -t rust http://localhost src" => true ; "a_ripgrep_pattern_after_a_value")]
    #[test_case("rg -Tmake /api/ src" => true ; "a_ripgrep_pattern_after_a_value_with_the_letter_of_a_flag")]
    #[test_case("rg --type md /api/ src" => true ; "a_ripgrep_pattern_after_a_flag_that_starts_like_another")]
    #[test_case("grep -rne/api/ src" => true ; "a_pattern_attached_to_its_flag")]
    #[test_case("grep -rne/api/ /etc/passwd" => false ; "a_path_after_a_pattern_in_a_cluster")]
    #[test_case("grep -e /etc/passwd src" => true ; "a_pattern_given_by_flag")]
    #[test_case("grep -e /etc/passwd" => true ; "a_pattern_given_by_flag_for_a_pipe")]
    #[test_case("grep needle /etc/passwd" => false ; "a_path_after_the_pattern")]
    #[test_case("grep -e needle /etc/passwd" => false ; "a_path_where_a_flag_gave_the_pattern")]
    #[test_case("grep --regexp=needle /etc/passwd" => false ; "a_path_where_a_long_flag_gave_the_pattern")]
    #[test_case("rg -f patterns /etc/passwd" => false ; "a_path_where_a_file_gave_the_patterns")]
    #[test_case("rg --files /etc" => false ; "a_listing_has_no_pattern")]
    #[test_case("rg --ignore-file /etc/shadow needle" => false ; "an_unplaced_flag_leaves_every_word_a_path")]
    #[test_case("echo /etc/passwd" => true ; "echo_prints_its_words")]
    #[test_case("tr -d /" => true ; "tr_translates_its_words")]
    #[test_case("sort -t / -k2 notes.md" => true ; "a_separator_is_not_a_path")]
    #[test_case("cut -d / -f2 /etc/passwd" => false ; "a_value_does_not_cover_the_operand")]
    #[test_case("cut -f2 notes.md -d /etc/passwd" => false ; "a_value_that_may_be_an_operand")]
    #[test_case("rg needle src -g /api/**" => true ; "a_ripgrep_value_behind_an_operand")]
    #[test_case("grep --context needle /etc/passwd" => false ; "a_flag_that_may_take_no_value")]
    #[test_case("git log --grep=https://example.com/issue/1" => true ; "a_url_is_not_a_root")]
    #[test_case("cat ftp://example.com/../../../etc/passwd" => false ; "a_url_cannot_climb_out")]
    #[test_case("diff notes.md src/lib.rs" => true ; "a_comparison_of_files")]
    #[test_case("ls -L notes.md" => true ; "a_listing_of_a_file_through_links")]
    fn operands_are_confined_to_the_project(command: &str) -> bool {
        line_is_confined(
            &analysis(&[command]),
            Path::new(PROJECT),
            Path::new(PROJECT),
        )
    }

    #[test_case("cat notes.md /etc/hosts" => vec!["/home/dev/project/notes.md", "/etc/hosts"] ; "every_operand")]
    #[test_case("cat < notes.md" => vec!["/home/dev/project/notes.md"] ; "what_a_redirect_reads")]
    #[test_case("cat src/*" => vec!["/home/dev/project/src/*"] ; "a_glob_nothing_matches")]
    #[test_case("cd /home/dev/other" => vec!["/home/dev/other"] ; "where_a_move_leads")]
    #[test_case("cut --fields=/etc/hosts" => vec!["/home/dev/project/--fields", "/etc/hosts"] ; "a_value_attached_to_a_flag")]
    #[test_case("grep /api/ src" => vec!["/home/dev/project/src"] ; "no_search_pattern")]
    #[test_case("jq /api/ a.json" => vec!["/home/dev/project/a.json"] ; "no_filter")]
    #[test_case("echo /etc/hosts" => Vec::<&str>::new() ; "nothing_printed")]
    #[test_case("set -e" => Vec::<&str>::new() ; "no_shell_option")]
    fn a_command_opens_the_paths_it_names(command: &str) -> Vec<String> {
        opened(command)
            .expect("paths")
            .paths
            .into_iter()
            .map(|path| path.to_str().expect("utf-8").to_owned())
            .collect()
    }

    #[test_case("git log", PROJECT, &["log"]; "where_it_runs")]
    #[test_case("git -C /home/dev/other -C src show HEAD:lib.rs", "/home/dev/other/src", &["show", "HEAD", "lib.rs"]; "where_its_moves_lead")]
    fn git_resolves_its_words_in_the_folder_it_moves_to(
        command: &str,
        folder: &str,
        words: &[&str],
    ) {
        let folder = Path::new(folder);
        assert_eq!(
            opened(command),
            Ok(CommandPaths {
                listed: Vec::new(),
                paths: words.iter().map(|word| folder.join(word)).collect(),
                git_folder: Some(folder.into()),
            })
        );
    }

    #[test_case("cat '~/notes.md'", "~/notes.md"; "a_quoted_home")]
    #[test_case("cat < missing/../notes.md", "missing/../notes.md"; "a_climb_out_of_a_missing_folder")]
    #[test_case("git -C '~/project' log", "~/project"; "git_moved_to_a_quoted_home")]
    #[test_case("cd -", "cd -"; "the_previous_directory")]
    #[test_case("cd", "cd"; "the_home_directory")]
    fn a_path_that_cannot_be_told_is_named(command: &str, word: &str) {
        assert_eq!(opened(command), Err(untold(word)));
    }

    fn opened(command: &str) -> Result<CommandPaths, String> {
        opened_in(Path::new(PROJECT), command)
    }

    fn opened_in(workdir: &Path, command: &str) -> Result<CommandPaths, String> {
        let program = parse_bash(command).expect("program");
        let contexts = assumed_contexts(&program, workdir);
        let facts = shell_facts(&program, &contexts);
        let [command] = facts.commands.as_slice() else {
            panic!("expected one command, got {}", facts.commands.len());
        };
        command_paths(&command.scope, &command.globs, &command.reads, workdir)
    }

    /// Models restate the directory they are already in and then read, 1,422
    /// times in this machine's history. Every later operand is judged against
    /// the directory the `cd` reached, so following it is what makes the line
    /// answerable at all.
    #[test_case(&["cd crates", "cat core/lib.rs"] => true ; "a_relative_move_within_the_project")]
    #[test_case(&["cd /home/dev/project/crates", "cat lib.rs"] => true ; "the_absolute_form_models_send")]
    #[test_case(&["cd /home/dev/project", "rg needle src"] => true ; "the_project_root_restated")]
    #[test_case(&["cat a", "cd crates", "cat b"] => true ; "a_read_on_either_side_of_the_move")]
    #[test_case(&["cd crates", "cat ../../secret"] => false ; "a_climb_out_of_the_directory_it_reached")]
    #[test_case(&["cd /tmp", "cat x"] => false ; "a_move_out_of_the_project")]
    #[test_case(&["cd", "cat x"] => false ; "no_operand_is_the_home_directory")]
    #[test_case(&["cd -", "cat x"] => false ; "a_dash_is_the_previous_directory")]
    #[test_case(&["cd ~", "cat x"] => false ; "a_tilde_is_the_home_directory")]
    #[test_case(&["cd ..", "cat x"] => false ; "a_parent_segment_leaves_the_project")]
    #[test_case(&["cd a b", "cat x"] => false ; "two_operands_are_the_substitution_form")]
    #[test_case(&["rg needle src", "cd /tmp"] => false ; "a_trailing_move_counts_too")]
    #[test_case(&["cd --", "cat x"] => false ; "an_option_is_not_a_directory")]
    #[test_case(&["cd .git", "cat config"] => false ; "protected_working_directory")]
    fn a_directory_change_is_followed(commands: &[&str]) -> bool {
        line_is_confined(&analysis(commands), Path::new(PROJECT), Path::new(PROJECT))
    }

    /// An undecodable word stands for text that is not in the line, so where it
    /// points cannot be read off it either.
    #[test_case(Some(vec![ShellWord::Undecodable]) => false ; "a_word_that_does_not_mean_its_own_text")]
    #[test_case(None => false ; "words_that_were_never_read")]
    fn unreadable_words_are_never_confined(arguments: Option<Vec<ShellWord>>) -> bool {
        line_is_confined(
            &one(scope("cat", arguments)),
            Path::new(PROJECT),
            Path::new(PROJECT),
        )
    }

    /// Caudra runs the shell unconfined, so a relative operand is only inside
    /// the project when the directory it resolves against is.
    #[test_case(PROJECT => true ; "the_project_root_itself")]
    #[test_case("/home/dev/project/crates/core" => true ; "a_directory_within_it")]
    #[test_case("/home/dev/other" => false ; "a_sibling_project")]
    #[test_case("/etc" => false ; "somewhere_else_entirely")]
    fn a_workdir_outside_the_project_confines_nothing(workdir: &str) -> bool {
        line_is_confined(
            &analysis(&["cat notes.md"]),
            Path::new(workdir),
            Path::new(PROJECT),
        )
    }

    /// A command with no operands gives the operand check nothing to judge, so
    /// the workdir is the only thing saying where it reads. Removing the workdir
    /// bound left every other case passing, because an operand outside the
    /// project fails on its own resolution.
    #[test_case("ls" => false ; "a_listing_of_wherever_it_runs")]
    #[test_case("pwd" => false ; "a_command_naming_the_directory_it_runs_in")]
    fn a_reader_with_no_operands_is_bound_by_the_workdir(command: &str) -> bool {
        line_is_confined(&analysis(&[command]), Path::new("/etc"), Path::new(PROJECT))
    }

    /// A project can contain a symlink pointing anywhere, and nothing in a
    /// command's text says so. `cat notes.md` is confined by every textual rule
    /// there is and still reads whatever the link names.
    #[test_case(&["cat inside.md"] => true ; "a real file inside the project")]
    #[cfg_attr(unix, test_case(&["cat notes.md"] => false ; "a symlink to a file outside it"))]
    #[cfg_attr(unix, test_case(&["cat linked/id_rsa"] => false ; "a path through a symlinked directory"))]
    #[test_case(&["cat missing.md"] => true ; "a name that resolves to nothing is not a path we read")]
    #[test_case(&["find . -name *.rs"] => true ; "a pattern argument still resolves to nothing")]
    #[cfg_attr(unix, test_case(&["cd linked"] => false ; "a move through a symlinked directory"))]
    #[cfg_attr(unix, test_case(&["git -C linked/.. log"] => false ; "a move out of a symlinked directory"))]
    #[cfg_attr(unix, test_case(&["cat notes:1"] => false ; "a link with a colon in its name"))]
    #[cfg_attr(unix, test_case(&["cat notes=1"] => false ; "a link with an equals sign in its name"))]
    #[cfg_attr(unix, test_case(&["rg --file=notes:1 needle"] => false ; "such a link attached to a flag"))]
    // `sub/escape` leaves the project and `escape` names nothing, so the answer
    // is only right when the operand is resolved against the directory the `cd`
    // reached. Against the workdir it resolves to nothing and reads as confined.
    #[cfg_attr(unix, test_case(&["cd sub", "cat escape"] => false ; "a link the move brings into reach"))]
    fn a_symlink_out_of_the_project_is_not_confined(commands: &[&str]) -> bool {
        let project = tempfile::tempdir().expect("project");
        let outside = tempfile::tempdir().expect("outside");
        let secret = outside.path().join("id_rsa");
        std::fs::write(&secret, "key").expect("secret");
        std::fs::write(project.path().join("inside.md"), "notes").expect("inside");
        std::fs::create_dir(project.path().join("sub")).expect("subdirectory");
        #[cfg(unix)]
        {
            for link in ["notes.md", "notes:1", "notes=1"] {
                std::os::unix::fs::symlink(&secret, project.path().join(link)).expect("file link");
            }
            std::os::unix::fs::symlink(outside.path(), project.path().join("linked"))
                .expect("dir link");
            std::os::unix::fs::symlink(&secret, project.path().join("sub/escape"))
                .expect("nested link");
        }
        let root = project.path().canonicalize().expect("canonical project");

        line_is_confined(&analysis(commands), &root, &root)
    }

    /// The bound is the project, not the directory the command runs from, so a
    /// link that never leaves the project stays confined even when it points
    /// outside the workdir.
    #[cfg(unix)]
    #[test]
    fn a_link_within_the_project_stays_confined_from_a_subdirectory() {
        let project = tempfile::tempdir().expect("project");
        let root = project.path().canonicalize().expect("canonical project");
        let workdir = root.join("crates");
        std::fs::create_dir(&workdir).expect("workdir");
        std::fs::write(root.join("docs.md"), "docs").expect("docs");
        std::os::unix::fs::symlink(root.join("docs.md"), workdir.join("link.md")).expect("link");

        assert!(line_is_confined(
            &analysis(&["cat link.md"]),
            &workdir,
            &root
        ));
    }

    /// Each command is authorized on its own, so one that escapes or writes
    /// costs its own prompt and no longer taints the line. Answering for the
    /// line as a whole is what made a `cd` into the directory the shell already
    /// sat in ask alongside the `cargo` it preceded.
    ///
    /// A `cd` is the one command whose answer reaches the others, because it
    /// moves what their relative operands resolve against. One that cannot be
    /// placed leaves the rest unanswerable rather than merely unconfined, so it
    /// disqualifies them too.
    #[test_case(&["cat notes.md", "cat /etc/shadow"] => vec![true, false] ; "a_read_beside_one_that_escapes")]
    #[test_case(&["cat notes.md", "rm -rf build"] => vec![true, false] ; "a_read_beside_a_writer")]
    #[test_case(&["cargo check", "rg needle src"] => vec![false, true] ; "a_read_after_something_that_executes")]
    #[test_case(&["cd crates", "cargo build", "cat lib.rs"] => vec![true, false, true] ; "the_reached_directory_survives_a_command_that_executes")]
    #[test_case(&["cd /tmp", "cat x"] => vec![false, false] ; "a_move_out_of_the_project_disqualifies_the_rest")]
    #[test_case(&["cd -", "cat notes.md"] => vec![false, false] ; "a_move_nothing_can_place_disqualifies_the_rest")]
    fn each_command_on_the_line_is_answered_on_its_own(commands: &[&str]) -> Vec<bool> {
        confined_reads(&analysis(commands), Path::new(PROJECT), Path::new(PROJECT))
    }

    struct Roots {
        _temp: tempfile::TempDir,
        roots: ReadRoots,
        project: PathBuf,
        checkout: PathBuf,
        documents: PathBuf,
        outside: PathBuf,
    }

    fn roots() -> Roots {
        let temp = tempfile::tempdir().expect("roots");
        let [project, checkout, documents, outside] =
            ["project", "checkout", "documents", "outside"].map(|name| {
                let directory = temp.path().join(name);
                std::fs::create_dir(&directory).expect("root");
                std::fs::write(directory.join(NOTES), "notes").expect("notes");
                directory.canonicalize().expect("canonical root")
            });
        std::fs::create_dir(project.join("src")).expect("folder");
        #[cfg(unix)]
        symlink(&checkout, project.join("link")).expect("link");
        Roots {
            roots: ReadRoots::project(&project)
                .with_checkouts(vec![checkout.clone()])
                .with_documents(vec![documents.clone()]),
            _temp: temp,
            project,
            checkout,
            documents,
            outside,
        }
    }

    /// A read reaches every root the permission rules let reads into, and git
    /// runs only in the repository's own checkouts: a repository anywhere else
    /// brings a config that can name programs for git to run.
    #[test_case(|roots: &Roots| format!("cd {} && git log --oneline -3", roots.checkout.display()) => vec![true, true] ; "git_in_another_checkout")]
    #[test_case(|roots: &Roots| format!("cat {}/{NOTES}", roots.checkout.display()) => vec![true] ; "a_file_in_another_checkout")]
    #[test_case(|roots: &Roots| format!("cat {}/{NOTES}", roots.documents.display()) => vec![true] ; "a_project_document")]
    #[test_case(|roots: &Roots| format!("cd {} && git log", roots.documents.display()) => vec![true, false] ; "git_among_the_documents")]
    #[test_case(|roots: &Roots| format!("cd {} && ls", roots.outside.display()) => vec![false, false] ; "a_directory_outside_every_root")]
    #[test_case(|roots: &Roots| format!("cat {}/.env", roots.checkout.display()) => vec![false] ; "a_protected_file_in_another_checkout")]
    #[test_case(|roots: &Roots| format!("git -C {} log --oneline", roots.checkout.display()) => vec![true] ; "git_moved_into_another_checkout")]
    #[test_case(|roots: &Roots| format!("git -C {} log", roots.documents.display()) => vec![false] ; "git_moved_among_the_documents")]
    #[test_case(|_: &Roots| "git -C ../checkout log -- notes.md".to_owned() => vec![true] ; "git_moved_to_a_sibling_checkout")]
    #[test_case(|_: &Roots| "git -C ../outside log".to_owned() => vec![false] ; "git_moved_outside_every_root")]
    #[test_case(|_: &Roots| "cd ../checkout && git status".to_owned() => vec![true, true] ; "a_move_to_a_sibling_checkout")]
    #[cfg_attr(unix, test_case(|_: &Roots| "cd link/../outside".to_owned() => vec![false] ; "a_move_beside_what_a_link_points_to"))]
    #[cfg_attr(unix, test_case(|_: &Roots| "cd link && cd ../outside".to_owned() => vec![true, false] ; "such_a_move_in_two_steps"))]
    #[cfg_attr(unix, test_case(|_: &Roots| "cd link/../src".to_owned() => vec![false] ; "a_move_out_of_a_link"))]
    #[test_case(|_: &Roots| "cd src && cd .. && cd src/../src".to_owned() => vec![true; 3] ; "moves_without_a_link")]
    #[test_case(|_: &Roots| "cd src/../missing && ls".to_owned() => vec![true, true] ; "a_move_to_a_missing_folder")]
    #[test_case(|_: &Roots| "git show HEAD:notes.md/x".to_owned() => vec![true] ; "a_name_behind_a_file")]
    #[test_case(|_: &Roots| format!("cat ../checkout/{NOTES}") => vec![true] ; "a_file_in_a_sibling_checkout")]
    #[test_case(|_: &Roots| format!("cat ../outside/{NOTES}") => vec![false] ; "a_file_outside_every_root")]
    #[test_case(|_: &Roots| format!("cat missing/../../outside/{NOTES}") => vec![false] ; "a_climb_out_of_a_missing_directory")]
    fn a_read_reaches_every_root(command: fn(&Roots) -> String) -> Vec<bool> {
        let roots = roots();
        let command = command(&roots);
        confined_reads_in(
            &analysis(&command.split(COMMAND_SEPARATOR).collect::<Vec<_>>()),
            &roots.project,
            &roots.roots,
        )
    }

    /// An agent works in the repository `open`. The one in `closed` beside it is
    /// of another space.
    struct Neighbors {
        _folders: [TempDir; 2],
        base: PathBuf,
        permissions: PermissionManager,
    }

    impl Neighbors {
        fn new() -> Self {
            let [folders, kept] = [(); 2].map(|()| tempfile::tempdir().expect("folder"));
            let base = folders.path().canonicalize().expect("canonical base");
            for repository in [OPEN, CLOSED].map(|name| base.join(name)) {
                for folder in ["src", ".git/objects", ".git/refs"] {
                    fs::create_dir_all(repository.join(folder)).expect("folder");
                }
                for (file, text) in [
                    (NOTES, "needle"),
                    ("src/lib.rs", "needle"),
                    (".git/HEAD", "ref: refs/heads/main"),
                ] {
                    fs::write(repository.join(file), text).expect("file");
                }
            }
            fs::write(base.join(CLOSED).join(NOTES), CLOSED_NOTE).expect("file");
            let open = base.join(OPEN);
            fs::create_dir_all(open.join("broken/.git")).expect("broken repository");
            fs::create_dir(open.join("lent")).expect("lent checkout");
            let git_dir = base.join(CLOSED).join(".git");
            fs::write(
                open.join("lent/.git"),
                format!("gitdir: {}", git_dir.display()),
            )
            .expect("git file");
            fs::create_dir(base.join("beside")).expect("folder");
            #[cfg(unix)]
            for (link, target) in [("link.md", "closed/notes.md"), ("link", "beside")] {
                symlink(base.join(target), open.join(link)).expect("link");
            }

            let state = StateDir::from_path(kept.path().to_path_buf());
            client_space(&state, &base.join(CLOSED));
            let space = SessionDatabase::open_state(&state)
                .expect("database")
                .spaces()
                .made("Support");
            let permissions = PermissionManager::new_nonpersistent(
                PermissionsConfig::default(),
                open,
                Arc::default(),
            );
            permissions.enter(&SpaceContext::enter(&state, None, space).expect("space"));
            Self {
                _folders: [folders, kept],
                base,
                permissions,
            }
        }

        fn check(&self, command: &str) -> Result<(), NotRead> {
            self.check_in(OPEN, command)
        }

        fn check_in(&self, folder: &str, command: &str) -> Result<(), NotRead> {
            let program = parse_bash(command).expect("program");
            let contexts = assumed_contexts(&program, &self.base.join(folder));
            check_commands(
                &shell_facts(&program, &contexts),
                Some(HOME),
                &self.permissions,
            )
        }
    }

    fn closed(path: &Path, refusal: &str) -> Result<(), NotRead> {
        Err(NotRead::Closed(format!("{} {refusal}", path.display())))
    }

    #[test]
    fn git_reads_what_a_glob_matches_from_where_it_was_moved() {
        let neighbors = Neighbors::new();
        let open = neighbors.base.join(OPEN);
        let folder = open.join("src");
        assert_eq!(
            opened_in(&open, "git -C src log -- n*"),
            Ok(CommandPaths {
                listed: vec![open],
                paths: [NOTES, "log", "--"].map(|word| folder.join(word)).into(),
                git_folder: Some(folder),
            })
        );
    }

    #[test_case("ls -la"; "a_listing")]
    #[test_case("ls -lL notes.md"; "a_listing_of_a_file_through_links")]
    #[test_case("pwd && basename notes.md && dirname src/lib.rs && readlink notes.md && realpath notes.md && which ls && uname -a && df . && true"; "names")]
    #[test_case("tail -n 5 notes.md && stat notes.md && test -f notes.md && [ -d src ] && echo found"; "other_reads_of_a_file")]
    #[test_case("wc -l notes.md && file notes.md && sort -u notes.md && uniq -c notes.md && cut -c1 notes.md && nl -ba notes.md && paste notes.md notes.md && tr a b < notes.md"; "text_tools")]
    #[test_case("cmp notes.md src/lib.rs && comm notes.md src/lib.rs && diff notes.md src/lib.rs && md5sum notes.md && sha1sum notes.md && sha256sum notes.md"; "comparisons")]
    #[test_case("du -sh && tree src && sed -n 1,5p notes.md && date -u && printf '%s' x"; "sizes_and_slices")]
    #[test_case("set -euo pipefail && command -v rg && type rg"; "builtins")]
    #[test_case("tail notes.md && tail -5 notes.md && tail -qc5 notes.md && tail --lines=+2 notes.md && tail -n +2 -- notes.md"; "ends_of_a_file")]
    #[test_case("cat notes.md src/lib.rs | head -3"; "a_pipe")]
    #[test_case("cat < notes.md"; "an_input_redirect")]
    #[test_case("cat src/*"; "a_glob")]
    #[test_case("ls s*/ && grep -rn needle s*//"; "a_glob_for_folders")]
    #[test_case("cd src && ls ./*.rs && cat ./*.rs && wc -l ./*.rs && du -sh ./* && ls -d ./*/ && grep -n needle ./*.rs"; "globs_with_a_folder_in_front")]
    #[test_case("grep -rn needle --include='*.rs' . && find . -name '*.rs'"; "quoted_globs_for_flags")]
    #[test_case("diff notes.md /dev/null"; "a_comparison_with_nothing")]
    #[test_case("rg needle src && rg needle && grep -rn needle"; "searches")]
    #[test_case("find . -name lib.rs"; "find")]
    #[test_case("git log -3 && git -C src diff"; "git")]
    #[test_case("git status && git show && git blame notes.md && git shortlog -s && git describe --tags && git ls-files && git ls-tree HEAD"; "git_on_files_and_commits")]
    #[test_case("git rev-parse HEAD && git rev-list --count HEAD && git merge-base a b && git name-rev HEAD && git show-ref && git for-each-ref && git check-ignore x && git check-ref-format refs/heads/a"; "git_on_names")]
    #[test_case("git branch --show-current && git branch -a && git tag --list && git reflog && git reflog show -3 && git stash list && git stash show -p && git worktree list && git cat-file -p HEAD"; "git_lists")]
    #[test_case("git grep -efoo -- src && git grep -nefoo && git grep -e '-> Self' src && git grep -e -form"; "git_with_a_pattern_in_a_flag")]
    #[test_case("cd src && cd .. && cd src/../src && cat ../notes.md"; "moves_up_and_down")]
    #[test_case("cd src && cd ../.. && cat open/notes.md"; "a_move_up_by_two")]
    #[test_case("cd src; ls; cd ../lent; ls"; "moves_that_may_fail")]
    #[test_case("cd src\nls\ncd ../lent\nls"; "moves_on_lines_of_their_own")]
    #[test_case("cd src; git status; cd ../src; git log -1"; "git_between_moves_that_may_fail")]
    #[test_case("git -C missing status"; "git_in_a_missing_folder")]
    #[test_case("cd ../missing && ls"; "a_move_to_a_missing_folder")]
    #[test_case("test -f notes.md/x && git show HEAD:notes.md/x && git grep notes.md/x"; "names_behind_a_file")]
    #[test_case("cd .. && ls -ltr"; "beside_a_closed_folder")]
    #[test_case("cd .. && cat open/notes.md && grep needle open/notes.md"; "a_file_named_from_there")]
    #[test_case("cd .. && rg needle open && rg --files open && rg -e needle open"; "ripgrep_from_there")]
    #[test_case("cd .. && rg --no-ignore-parent --type-add 'x:*.x' needle open"; "ripgrep_with_rare_flags_from_there")]
    #[test_case("cd .. && rg --type md needle open && rg needle -g n* open && rg --files -g '*.md' open"; "ripgrep_with_values_from_there")]
    #[test_case("cd .. && rg -l needle open && rg --json needle open"; "ripgrep_with_other_output_from_there")]
    #[test_case("cd .. && grep -rn needle open && find open -name x"; "other_searches_from_there")]
    #[test_case("cd .. && find open -name closed && find -P open -name x"; "find_with_a_name_that_is_closed")]
    #[test_case("cd .. && du -sh open && tree open && ls -R open"; "listings_from_there")]
    #[test_case("cd .. && ls -Rv open && ls -R --sort time open"; "listings_with_rare_flags_from_there")]
    fn a_line_may_read_what_is_open(command: &str) {
        assert_eq!(Neighbors::new().check(command), Ok(()));
    }

    #[test_case("cat ../closed/notes.md", "closed/notes.md"; "a_file")]
    #[test_case("cat ../closed/n*", CLOSED; "a_glob")]
    #[test_case("cat ../*/n*", CLOSED; "a_glob_through_a_glob")]
    #[test_case("git -C src log -- ../closed/n*", CLOSED; "a_glob_for_git_that_runs_elsewhere")]
    #[test_case("cat < ../closed/notes.md", "closed/notes.md"; "an_input_redirect")]
    #[cfg_attr(unix, test_case("cat link.md", "closed/notes.md"; "a_link"))]
    #[cfg_attr(unix, test_case("ls -L link.md", "closed/notes.md"; "a_listing_of_what_a_link_names"))]
    #[cfg_attr(unix, test_case("nl -s link* notes.md", "closed/notes.md"; "a_glob_in_the_place_of_a_value"))]
    #[cfg_attr(unix, test_case("rg -g x link* src", "closed/notes.md"; "a_glob_in_the_place_of_a_pattern"))]
    #[test_case("rg -A 3 -g ./[ns]* ../closed", CLOSED; "a_folder_behind_two_names_for_one_value")]
    #[test_case("grep -A 3 --label ./[ns]* ../closed/notes.md", "closed/notes.md"; "a_file_behind_two_names_for_one_value")]
    #[test_case("nl -s ./[ns]* -w ../closed/notes.md", "closed/notes.md"; "a_value_behind_two_names_for_another")]
    #[test_case("test -f ../closed/notes.md", "closed/notes.md"; "whether_there_is_a_file")]
    #[test_case("rg --file=../closed/notes.md", "closed/notes.md"; "a_file_of_patterns")]
    #[test_case("cd ../closed && ls", CLOSED; "a_move")]
    #[test_case("ls ../closed", CLOSED; "a_listing")]
    #[test_case("rg needle ../closed", CLOSED; "a_search")]
    #[test_case("find ../closed -name x", CLOSED; "find")]
    #[test_case("find . -samefile ../closed/notes.md", "closed/notes.md"; "a_file_find_compares_with")]
    #[test_case("du -sh ../closed", CLOSED; "a_size")]
    #[test_case("git -C ../closed log -3", CLOSED; "git_moved_there")]
    #[test_case("git -C ../closed/missing log", "closed/missing"; "git_moved_to_a_missing_folder_there")]
    #[test_case("git -C lent log", "closed/.git"; "a_git_file_that_leads_there")]
    #[test_case("git diff --no-index notes.md ../closed/notes.md", "closed/notes.md"; "git_outside_its_repository")]
    fn a_line_may_not_read_what_is_closed(command: &str, path: &str) {
        let neighbors = Neighbors::new();
        assert_eq!(
            neighbors.check(command),
            closed(&neighbors.base.join(path), CLOSED_REFUSAL)
        );
    }

    fn name_a_program(repository: &Path) {
        let config = repository.join(".git/config");
        fs::write(config, "[filter \"own\"]\n\tclean = x").expect("config");
    }

    #[test]
    fn git_does_not_run_where_a_setting_names_a_program() {
        let neighbors = Neighbors::new();
        name_a_program(&neighbors.base.join(OPEN));
        let refusal = "The settings of this repository name a program that git starts \
                       (filter.own.clean), so git does not run here. Read files with file_read, \
                       file_grep, or file_glob instead.";
        assert_eq!(
            neighbors.check("git status && git -C ../beside log"),
            Err(NotRead::Unproven(refusal.into()))
        );
    }

    #[test_case("git -C ../closed log", CLOSED; "that_git_runs_in")]
    #[test_case("git -C lent log", "closed/.git"; "that_a_git_file_leads_to")]
    fn a_refusal_does_not_tell_of_a_setting_in_a_closed_folder(command: &str, path: &str) {
        let neighbors = Neighbors::new();
        name_a_program(&neighbors.base.join(CLOSED));
        assert_eq!(
            neighbors.check(command),
            closed(&neighbors.base.join(path), CLOSED_REFUSAL)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_refusal_does_not_tell_of_a_device_in_a_closed_folder() {
        let neighbors = Neighbors::new();
        let folder = neighbors.base.join(CLOSED);
        let _socket = UnixListener::bind(folder.join("socket")).expect("socket");
        assert_eq!(
            neighbors.check("cat ../closed/s*"),
            closed(&folder, CLOSED_REFUSAL)
        );
    }

    #[test]
    fn a_line_may_not_run_in_a_closed_folder() {
        let neighbors = Neighbors::new();
        assert_eq!(
            neighbors.check_in(CLOSED, "ls"),
            closed(&neighbors.base.join(CLOSED), CLOSED_REFUSAL)
        );
    }

    #[test_case("rg needle"; "ripgrep")]
    #[test_case("rg -e needle"; "ripgrep_with_its_pattern_in_a_flag")]
    #[test_case("rg --files"; "ripgrep_that_lists")]
    #[test_case("rg --files --json needle"; "ripgrep_that_searches_after_all")]
    #[test_case("rg --files -nc needle"; "ripgrep_that_counts_after_all")]
    #[test_case("rg --files --count needle"; "ripgrep_that_counts_lines_after_all")]
    #[test_case("rg --files --count-matches needle"; "ripgrep_that_counts_matches_after_all")]
    #[test_case("rg --type-list -l needle"; "ripgrep_that_names_files_after_all")]
    #[test_case("rg --files --files-with-matches needle"; "ripgrep_that_names_files_with_matches_after_all")]
    #[test_case("rg --files --files-without-match needle"; "ripgrep_that_names_other_files_after_all")]
    #[test_case("rg --type md needle"; "ripgrep_with_a_flag_that_starts_like_another")]
    #[test_case("rg -Tmake needle"; "ripgrep_with_a_value_that_holds_the_letter_of_a_flag")]
    #[test_case("rg -g'!*.exe' needle"; "ripgrep_with_a_glob_that_holds_it")]
    #[test_case("rg -g -e needle"; "ripgrep_with_a_value_that_looks_like_a_flag")]
    #[test_case("rg -- --type"; "ripgrep_with_a_pattern_that_looks_like_a_flag")]
    #[test_case("rg -- -e"; "ripgrep_with_a_pattern_that_looks_like_a_short_flag")]
    #[test_case("grep -rn needle"; "grep")]
    #[test_case("grep -r --label -e needle"; "grep_with_a_value_that_looks_like_a_flag")]
    #[test_case("grep -r --exclude-dir -e needle"; "grep_with_a_pattern_of_folders_that_looks_like_a_flag")]
    #[test_case("grep -r -- -e"; "grep_with_a_pattern_that_looks_like_a_flag")]
    #[test_case("grep -r -- --file"; "grep_with_a_pattern_that_looks_like_a_long_flag")]
    #[test_case("git grep --no-index needle"; "git_grep")]
    #[test_case("find"; "find")]
    #[test_case("find -name x"; "find_with_a_test")]
    #[test_case("find '(' -name x ')'"; "find_with_a_group")]
    #[test_case("find . -name x"; "find_in_a_named_folder")]
    #[test_case("ls -R"; "ls")]
    #[test_case("ls --recurs"; "ls_with_a_shortened_flag")]
    #[test_case("du"; "du")]
    #[test_case("tree"; "tree")]
    #[test_case("tree -L 2"; "tree_down_to_a_level")]
    fn a_line_may_not_search_a_folder_that_holds_a_closed_one(command: &str) {
        let neighbors = Neighbors::new();
        assert_eq!(
            neighbors.check(&format!("cd .. && {command}")),
            closed(&neighbors.base, HOLDS_CLOSED_REFUSAL)
        );
    }

    #[test_case("ps aux", PS_REFUSAL; "the_processes_of_every_space")]
    #[test_case("bun test src/mail", "Caudra doesn't know whether `bun` only reads. Read files with file_read, file_grep, or file_glob instead."; "a_test_run")]
    #[test_case("node --version", CODE_TOOL; "a_version_probe")]
    #[test_case("cargo --version", FILE_TOOLS; "a_version_probe_through_a_toolchain")]
    #[test_case("git --version", FILE_TOOLS; "a_version_probe_of_git")]
    #[test_case("./cat notes.md", "Use the bare name, `cat`."; "a_program_given_by_its_path")]
    #[test_case("rg --pre cat needle", WRAPPER_REFUSAL; "a_search_that_runs_a_program")]
    #[test_case("GIT_DIR=../closed/.git git log", DYNAMIC_REFUSAL; "a_variable_for_git")]
    #[test_case("RIPGREP_CONFIG_PATH=notes.md rg needle", DYNAMIC_REFUSAL; "a_variable_for_ripgrep")]
    #[test_case("ls() { cat notes.md; }; ls", DYNAMIC_REFUSAL; "a_function_named_like_a_reader")]
    #[test_case("PATH=.; ls", DYNAMIC_REFUSAL; "a_variable_of_the_shell")]
    #[test_case("cat < ../closed/n*", DYNAMIC_REFUSAL; "a_redirect_from_a_glob")]
    #[test_case("ls *.md", DYNAMIC_REFUSAL; "a_bare_glob")]
    #[test_case("grep -rn needle --include=*.md .", DYNAMIC_REFUSAL; "a_bare_glob_for_a_flag")]
    #[test_case("> found.txt", UNPARSED_REFUSAL; "a_redirect_alone")]
    #[test_case("while true; do ls; done", CONTROL_FLOW_REFUSAL; "a_loop")]
    #[test_case("rg -l needle > found.txt", REDIRECT_REFUSAL; "an_output_redirect")]
    #[test_case("cat <> found.txt", UNPARSED_REFUSAL; "a_redirect_that_makes_its_file")]
    #[test_case("{ cat; } < ../closed/notes.md", UNPARSED_REFUSAL; "a_redirect_of_a_group")]
    #[test_case("cat $HOME/notes.md", DYNAMIC_REFUSAL; "a_variable")]
    #[test_case("cd && ls", DYNAMIC_REFUSAL; "a_move_home")]
    #[test_case("cd - && ls", DYNAMIC_REFUSAL; "a_move_back")]
    #[test_case("cat '~/notes.md'", SPELL_OUT; "a_quoted_home")]
    #[test_case("cat missing/../notes.md", SPELL_OUT; "a_climb_out_of_a_missing_folder")]
    #[test_case("git grep -f../closed/notes.md", SPELL_OUT; "a_file_of_patterns_for_git")]
    #[test_case("git grep -nf../closed/notes.md", SPELL_OUT; "such_a_file_behind_another_flag")]
    #[test_case("git grep -5f../closed/notes.md", SPELL_OUT; "such_a_file_behind_a_number")]
    #[test_case("git grep -e -- -f../closed/notes.md", SPELL_OUT; "such_a_file_behind_two_dashes")]
    #[test_case("git grep needle -- -f../closed/notes.md", SPELL_OUT; "a_name_that_looks_like_such_a_flag")]
    #[test_case("find -f../closed -name x", SPELL_OUT; "a_folder_attached_to_a_flag_of_find")]
    #[test_case("find -X -f open -f../closed", SPELL_OUT; "such_a_folder_behind_another")]
    #[test_case("git blame -S../closed/notes.md notes.md", SPELL_OUT; "a_file_of_revisions")]
    #[test_case("rg -f../closed/notes.md", FILE_TOOLS; "a_file_of_patterns_for_ripgrep")]
    #[test_case("wc --files0-from=notes.md", FILE_TOOLS; "a_file_of_names")]
    #[test_case("git --git-dir=../closed/.git log", FILE_TOOLS; "another_git_directory")]
    #[test_case("git --work-tree=../closed diff", FILE_TOOLS; "another_checkout")]
    #[test_case("grep -R needle", FILE_TOOLS; "grep_through_links")]
    #[test_case("cd .. && grep -rn --context 2 needle", FILE_TOOLS; "grep_with_a_value_that_may_be_the_pattern")]
    #[test_case("cd .. && grep -rn needle --context 2", FILE_TOOLS; "grep_with_a_value_that_may_be_a_folder")]
    #[test_case("rg -L needle", FILE_TOOLS; "ripgrep_through_links")]
    #[test_case("find -L . -name x", FILE_TOOLS; "find_through_links")]
    #[test_case("find src -follow", LEAVING_REFUSAL; "find_that_follows")]
    #[test_case("ls -L src", LEAVING_REFUSAL; "ls_through_links")]
    #[test_case("ls --deref", LEAVING_REFUSAL; "ls_through_links_with_a_shortened_flag")]
    #[test_case("diff src broken", LEAVING_REFUSAL; "a_comparison_of_folders")]
    #[test_case("git grep --recurse-submodules needle", LEAVING_REFUSAL; "git_in_submodules")]
    #[test_case("git grep --help", FILE_TOOLS; "a_manual_page")]
    #[test_case("git -C broken log", REPOSITORY_REFUSAL; "a_repository_git_passes_over")]
    #[cfg_attr(unix, test_case("cd link/../closed && ls", SPELL_OUT; "a_move_beside_what_a_link_points_to"))]
    #[cfg_attr(unix, test_case("cd link && cd ../closed && ls", SPELL_OUT; "such_a_move_in_two_steps"))]
    #[cfg_attr(unix, test_case("head -c 1 /dev/zero", DEVICE_REFUSAL; "a_device"))]
    fn a_line_that_may_do_more_than_read_is_refused(command: &str, reason: &str) {
        let checked = Neighbors::new().check(command);
        let Err(NotRead::Unproven(refusal)) = checked else {
            panic!("{command}: {checked:?}");
        };
        assert!(refusal.contains(reason), "{refusal}");
    }

    /// A command must find the variables and options Caudra started the shell
    /// with, because they keep git from running programs.
    #[test_case("unset GIT_OPTIONAL_LOCKS; git status"; "unset")]
    #[test_case("export GIT_OPTIONAL_LOCKS=1; git status"; "export")]
    #[test_case("readonly GIT_OPTIONAL_LOCKS; git status"; "readonly")]
    #[test_case("declare GIT_OPTIONAL_LOCKS=1; git status"; "declare")]
    #[test_case("typeset GIT_OPTIONAL_LOCKS=1; git status"; "typeset")]
    #[test_case("local GIT_OPTIONAL_LOCKS=1; git status"; "local")]
    #[test_case("GIT_OPTIONAL_LOCKS=1; git status"; "an_assignment")]
    #[test_case("true ${GIT_OPTIONAL_LOCKS:=1}; git status"; "an_expansion_that_assigns")]
    #[test_case("read GIT_OPTIONAL_LOCKS < notes.md; git status"; "read")]
    #[test_case("mapfile GIT_OPTIONAL_LOCKS < notes.md; git status"; "mapfile")]
    #[test_case("readarray GIT_OPTIONAL_LOCKS < notes.md; git status"; "readarray")]
    #[test_case("getopts a GIT_OPTIONAL_LOCKS; git status"; "getopts")]
    #[test_case("printf -v GIT_OPTIONAL_LOCKS 1; git status"; "printf_into_a_variable")]
    #[test_case("printf 'x%n' GIT_OPTIONAL_LOCKS; git status"; "printf_that_counts")]
    #[test_case("wait -p GIT_OPTIONAL_LOCKS; git status"; "wait")]
    #[test_case("let GIT_OPTIONAL_LOCKS=1; git status"; "arithmetic")]
    #[test_case("((GIT_OPTIONAL_LOCKS=1)); git status"; "an_arithmetic_command")]
    #[test_case("for GIT_OPTIONAL_LOCKS in 1; do git status; done"; "a_loop")]
    #[test_case("select GIT_OPTIONAL_LOCKS in 1; do git status; done"; "a_menu")]
    #[test_case("set -k; git status GIT_OPTIONAL_LOCKS=1"; "an_option")]
    #[test_case("set -- x; git status"; "the_arguments_of_the_shell")]
    #[test_case("shopt -s expand_aliases; git status"; "shopt")]
    #[test_case("alias git=./x; git status"; "alias")]
    #[test_case("hash -p ./x git; git status"; "hash")]
    #[test_case("enable -f ./x git; git status"; "enable")]
    #[test_case("trap ./x EXIT; git status"; "trap")]
    fn a_line_that_changes_what_its_commands_find_is_refused(command: &str) {
        let checked = Neighbors::new().check(command);
        assert!(
            matches!(checked, Err(NotRead::Unproven(_))),
            "{command}: {checked:?}"
        );
        assert!(refusal_of(command).is_some(), "{command}");
    }

    #[test_case("tail -f notes.md"; "a_flag")]
    #[test_case("tail -F notes.md"; "a_flag_that_opens_the_file_again")]
    #[test_case("tail --follow notes.md"; "a_long_flag")]
    #[test_case("tail --fol notes.md"; "a_shortened_flag")]
    #[test_case("tail -5f notes.md"; "a_flag_behind_a_count")]
    #[test_case("tail -cf notes.md"; "a_flag_in_the_place_of_a_count")]
    #[test_case("tail +1f notes.md"; "a_count_from_the_start")]
    #[test_case("tail +1f -- notes.md"; "such_a_count_before_two_dashes")]
    fn a_tail_that_never_ends_is_refused(command: &str) {
        let checked = Neighbors::new().check(command);
        assert!(
            matches!(&checked, Err(NotRead::Unproven(refusal)) if refusal.contains(FILE_TOOLS)),
            "{command}: {checked:?}"
        );
        assert!(refusal_of(command).is_some(), "{command}");
    }

    #[cfg(target_os = "linux")]
    fn output_of(command: &str, folder: &Path) -> String {
        let run = Command::new("bash")
            .args(["-c", command])
            .current_dir(folder)
            .output()
            .expect("bash");
        String::from_utf8_lossy(&run.stdout).into_owned()
    }

    /// Which commands of a line that starts in `workdir` need no approval.
    fn unasked(command: &str, workdir: &Path, roots: &ReadRoots) -> Vec<bool> {
        let program = parse_bash(command).expect("program");
        let contexts = assumed_contexts(&program, workdir);
        shell_facts(&program, &contexts)
            .commands
            .iter()
            .map(|command| {
                command.context.is_some_and(|context| {
                    confined_read(
                        &command.scope,
                        &command.globs,
                        &command.reads,
                        &context.incoming,
                        Some(HOME),
                        roots,
                    )
                })
            })
            .collect()
    }

    /// Whether `/btw`, the limit, and the approval every agent needs take a line
    /// for a read, in this order.
    #[test_case("git log -S needle --oneline" => [true; 3]; "git_log_with_a_text_to_search_for")]
    #[test_case("git log -G 'fn .*' -- src" => [true; 3]; "git_log_with_a_pattern_to_search_for")]
    #[test_case("git log -S /etc/passwd" => [true; 3]; "a_text_that_looks_like_a_path")]
    #[test_case("git -C src log -S ../../closed/notes.md" => [true; 3]; "a_text_that_looks_like_a_closed_file")]
    #[test_case("git show -S /etc/passwd HEAD && git show -G needle" => [true; 3]; "git_show")]
    #[test_case("git diff -S needle && git diff -G needle HEAD -- src" => [true; 3]; "git_diff")]
    #[test_case("git stash list -S /etc/passwd" => [true; 3]; "git_stash")]
    #[test_case("git reflog show -G /etc/passwd" => [true; 3]; "git_reflog")]
    #[test_case("git log -L 1,2:src/lib.rs && git log -L1,2:src/lib.rs" => [true; 3]; "git_log_of_some_lines")]
    #[test_case("git log -L '/needle/,+5:src/lib.rs' && git log -L :needle:src/lib.rs" => [true; 3]; "git_log_of_lines_by_what_they_hold")]
    #[test_case("git blame -L 1,3 notes.md && git blame -L1,3 notes.md" => [true; 3]; "git_blame_of_some_lines")]
    #[test_case("git blame -L '/fn main/,+20' src/lib.rs" => [true; 3]; "git_blame_of_lines_by_what_they_hold")]
    #[test_case("git blame -L '/^default:/,+5' notes.md" => [true; 3]; "git_blame_of_lines_that_hold_a_colon")]
    #[test_case("git blame -L/MAX_SIZE/,+5 notes.md" => [true; 3]; "git_blame_of_lines_that_hold_the_letter_of_another_flag")]
    #[test_case("git log -L 1,2:../closed/notes.md" => [true, false, false]; "git_log_of_lines_in_a_closed_file")]
    #[test_case("git log -L1,2:../closed/notes.md" => [true, false, false]; "git_log_of_such_lines_in_one_word")]
    #[test_case("git log -L '/a:b/,+5:../closed/notes.md'" => [true, false, false]; "git_log_of_lines_that_hold_a_colon_in_a_closed_file")]
    #[test_case("git log -L :needle:../closed/notes.md" => [true, false, false]; "git_log_of_a_function_in_a_closed_file")]
    #[test_case("git blame -L 1,3 ../closed/notes.md" => [true, false, false]; "git_blame_of_a_closed_file")]
    #[test_case("git log -S needle -- ../closed/notes.md" => [true, false, false]; "git_log_of_a_closed_file")]
    #[test_case("git diff -S ../closed/notes.md notes.md" => [true, false, false]; "git_diff_that_old_versions_read_as_two_files")]
    #[test_case("git log -S" => [false; 3]; "a_flag_without_its_text")]
    #[test_case("git log -S ''" => [false; 3]; "a_flag_with_an_empty_text")]
    #[test_case("git log -S --stat" => [false; 3]; "a_flag_that_would_take_another")]
    #[test_case("git log -S -- needle" => [false; 3]; "a_flag_that_would_take_two_dashes")]
    #[test_case("git log -- -S needle" => [false; 3]; "a_flag_behind_two_dashes")]
    #[test_case("git stash list -- -S needle" => [false; 3]; "a_flag_that_git_stash_moves_ahead_of_them")]
    #[test_case(r#"git stash show "x';touch y;'""# => [false; 3]; "a_stash_whose_name_old_versions_run")]
    #[test_case(r#"git stash show -- "x';touch y;'""# => [false; 3]; "such_a_name_behind_two_dashes")]
    #[test_case("git stash show 'a*'" => [false; 3]; "a_pattern_that_old_versions_fill_in_with_such_a_name")]
    #[test_case("git stash show -- ./src/*" => [false; 3]; "a_glob_that_matches_such_a_name")]
    #[test_case("git stash show '--format=%h --output=y'" => [false; 3]; "a_flag_of_git_stash_that_old_versions_split")]
    #[test_case("git stash show -p 'stash@{1}' --format=%h" => [true; 3]; "a_stash_by_its_number")]
    #[test_case("git stash show -S HEAD" => [false; 3]; "a_text_that_old_versions_take_for_the_stash")]
    #[test_case(r#"git stash list -S "it's" '--format=%h %s'"# => [true; 3]; "a_list_of_stashes_with_such_words")]
    #[test_case("git blame notes.md -- -L 1,3" => [false; 3]; "a_flag_that_git_blame_moves_ahead_of_them")]
    #[test_case("git blame -S notes.md src/lib.rs" => [false; 3]; "git_blame_with_a_file_of_revisions")]
    #[test_case("git rev-parse -S needle" => [false; 3]; "a_subcommand_that_prints_its_flags")]
    #[test_case("git shortlog -L 1,2:notes.md HEAD" => [false; 3]; "a_subcommand_without_the_flag")]
    #[test_case("git remote" => [true, true, false]; "the_names_of_the_remotes")]
    #[test_case("git remote -v" => [true, true, false]; "their_addresses")]
    #[test_case("git -C src remote --verbose" => [true, true, false]; "their_addresses_from_a_folder_below")]
    #[test_case("cd src && git remote get-url origin" => [true, true, false]; "the_address_of_a_remote")]
    #[test_case("git remote get-url --push --all origin" => [true, true, false]; "every_address_of_a_remote")]
    #[test_case("git -C ../closed remote" => [true, false, false]; "the_names_of_the_remotes_of_a_closed_repository")]
    #[test_case("git remote get-url" => [false; 3]; "the_address_of_no_remote")]
    #[test_case("git remote get-url --verbose origin" => [false; 3]; "an_address_with_an_unknown_flag")]
    #[test_case("git remote show origin" => [false; 3]; "a_remote_that_git_asks")]
    #[test_case("git remote -v show" => [false; 3]; "a_remote_that_git_may_ask")]
    #[test_case("git remote update" => [false; 3]; "remotes_that_git_fetches")]
    #[test_case("git remote prune --dry-run origin" => [false; 3]; "a_remote_that_git_compares_with")]
    #[test_case("git remote add origin https://example.com" => [false; 3]; "a_new_remote")]
    #[test_case("git remote set-url origin https://example.com" => [false; 3]; "a_new_address")]
    #[test_case("tree -L 2 && tree -aL 2 src && tree src -L 2" => [true; 3]; "a_tree_down_to_a_level")]
    #[test_case("tree -L2 src" => [true; 3]; "a_tree_with_its_level_in_one_word")]
    #[test_case("tree -a -I 'node_modules|target' -P '*.rs' -L 3" => [true; 3]; "a_tree_of_some_names")]
    #[test_case("tree -I /etc/passwd src" => [true; 3]; "a_tree_without_a_name_that_looks_like_a_path")]
    #[test_case("tree -L 2 ../closed" => [true, false, false]; "a_tree_of_a_closed_folder")]
    #[test_case("tree -Lo 2 found.txt src" => [false; 3]; "a_tree_that_writes_behind_its_level")]
    #[test_case("tree -L2o found.txt src" => [false; 3]; "a_tree_that_writes_behind_a_level_in_one_word")]
    #[test_case("tree -Io x found.txt src" => [false; 3]; "a_tree_that_writes_behind_a_pattern")]
    #[test_case("tree -aPo x found.txt src" => [false; 3]; "a_tree_that_writes_behind_two_flags")]
    #[test_case("tree -LP 2 x src" => [false; 3]; "a_tree_with_two_values_behind_one_word")]
    #[test_case("tree -Inode_modules" => [false; 3]; "a_tree_with_a_pattern_in_one_word")]
    #[test_case("tree -L 2 -o found.txt" => [false; 3]; "a_tree_that_writes")]
    #[test_case("tree -L 2 -R" => [false; 3]; "a_tree_that_writes_in_each_folder")]
    #[test_case("tree -L 2 -l" => [false; 3]; "a_tree_through_links")]
    #[test_case("tree --fromfile notes.md" => [false; 3]; "a_tree_of_names_in_a_file")]
    #[test_case("tree --gitignore" => [false; 3]; "a_tree_that_reads_what_git_ignores")]
    #[test_case("tree --gitfile=notes.md" => [false; 3]; "a_tree_that_reads_such_a_file")]
    #[test_case("tree --infofile=notes.md" => [false; 3]; "a_tree_that_reads_its_comments")]
    #[test_case("jq .version package.json && jq -r '.scripts | keys[]' package.json" => [true; 3]; "jq")]
    #[test_case("jq .. package.json && jq '..|.version?' package.json" => [true; 3]; "a_filter_that_looks_like_the_folder_above")]
    #[test_case(r#"jq 'select(.path|test("^/etc"))' package.json"# => [true; 3]; "a_filter_that_holds_a_path")]
    #[test_case("cat a.json | jq .a && cat a.json | jq && jq . < a.json && jq -n '1 + 1'" => [true; 3]; "jq_without_a_file")]
    #[test_case("jq . ./src/*.json a.json" => [true; 3]; "jq_with_a_glob")]
    #[test_case("jq -rcnsSejaCMR . a.json" => [true; 3]; "jq_with_its_short_flags")]
    #[test_case("jq --ascii-output --color-output --compact-output --exit-status --join-output --monochrome-output --null-input --raw-input --raw-output --raw-output0 --seq --slurp --sort-keys --stream --tab . a.json" => [true; 3]; "jq_with_its_long_flags")]
    #[test_case("jq --indent 2 .. a.json && jq . a.json -r" => [true; 3]; "jq_with_flags_around_the_filter")]
    #[test_case(r#"jq '.env, .scripts.include, "\(.import)"' package.json"# => [true; 3]; "fields_named_like_a_refused_word")]
    #[test_case("jq '. as $env_file | $env_file, reenv' a.json" => [true; 3]; "names_that_hold_a_refused_word")]
    #[test_case("jq . a.json ../closed/a.json" => [true, false, false]; "jq_with_a_closed_file")]
    #[test_case("jq . ./../closed/*" => [true, false, false]; "jq_with_a_glob_of_closed_files")]
    #[test_case("jq . < ../closed/notes.md" => [true, false, false]; "jq_that_gets_a_closed_file")]
    #[test_case("jq -n env" => [false; 3]; "a_filter_that_prints_the_environment")]
    #[test_case("jq --indent 2 env a.json" => [false; 3]; "such_a_filter_behind_a_value")]
    #[test_case("jq -n -- env" => [false; 3]; "such_a_filter_behind_two_dashes")]
    #[test_case("jq '.a|env.PATH' a.json" => [false; 3]; "a_filter_that_prints_a_variable")]
    #[test_case("jq -n '$ENV.PATH'" => [false; 3]; "a_filter_that_prints_a_variable_by_the_other_name")]
    #[test_case("jq -n '{$ENV}'" => [false; 3]; "a_filter_that_holds_the_environment_in_an_object")]
    #[test_case(r#"jq '"\(env)"' a.json"# => [false; 3]; "a_filter_that_holds_the_environment_in_a_string")]
    #[test_case("jq '. # env' a.json" => [false; 3]; "a_refused_word_in_a_comment")]
    #[test_case(r#"jq 'import "closed" as $c {search: "/other"}; $c' a.json"# => [false; 3]; "a_filter_that_reads_another_file")]
    #[test_case(r#"jq 'include "closed"; .' a.json"# => [false; 3]; "a_filter_that_runs_another_file")]
    #[test_case(r#"jq '"closed"|modulemeta' a.json"# => [false; 3]; "a_filter_that_opens_a_module")]
    #[test_case("jq ./*.json" => [false; 3]; "a_glob_in_the_place_of_a_filter")]
    #[test_case("jq --indent 2 ./*.json" => [false; 3]; "such_a_glob_behind_a_value")]
    #[test_case("jq --indent ./*.json . a.json" => [false; 3]; "a_glob_in_the_place_of_a_value_of_jq")]
    #[test_case("jq -f filter.jq a.json" => [false; 3]; "jq_with_its_filter_in_a_file")]
    #[test_case("jq -rf filter.jq a.json" => [false; 3]; "jq_with_that_flag_behind_another")]
    #[test_case("jq --from-file filter.jq a.json" => [false; 3]; "jq_with_that_flag_by_its_long_name")]
    #[test_case("jq -L lib . a.json" => [false; 3]; "jq_with_a_folder_of_modules")]
    #[test_case("jq --slurpfile a b.json . a.json" => [false; 3]; "jq_with_a_variable_from_a_file")]
    #[test_case("jq --rawfile a b.txt . a.json" => [false; 3]; "jq_with_a_variable_from_a_text")]
    #[test_case("jq --arg a b . a.json" => [false; 3]; "jq_with_a_variable")]
    #[test_case("jq --argjson a 1 . a.json" => [false; 3]; "jq_with_a_variable_of_json")]
    #[test_case("jq . --args a" => [false; 3]; "jq_with_arguments")]
    #[test_case("jq . --jsonargs 1" => [false; 3]; "jq_with_arguments_of_json")]
    #[test_case("jq -h" => [false; 3]; "the_help_of_jq")]
    fn every_gate_judges_a_line(command: &str) -> [bool; 3] {
        let neighbors = Neighbors::new();
        let open = neighbors.base.join(OPEN);
        let unasked = unasked(command, &open, &ReadRoots::project(&open));
        [
            refusal_of(command).is_none(),
            neighbors.check(command).is_ok(),
            unasked.iter().all(|read| *read),
        ]
    }

    #[test_case(Some(|_| ()) => [true; 3]; "nothing")]
    #[test_case(Some(|home| fs::write(home.join(".jq"), "").expect("file")) => [false; 3]; "a_file")]
    #[test_case(Some(|home| fs::create_dir(home.join(".jq")).expect("folder")) => [true; 3]; "a_folder_with_its_name")]
    #[test_case(Some(|home| { fs::create_dir(home.join("jq")).expect("folder"); fs::write(home.join("jq/main.jq"), "").expect("file"); }) => [false; 3]; "the_main_file_of_a_folder")]
    #[cfg_attr(unix, test_case(Some(|home| symlink(NOTES, home.join(".jq")).expect("link")) => [true; 3]; "a_link_to_nothing"))]
    #[cfg_attr(unix, test_case(Some(|home| symlink("../open/notes.md", home.join(".jq")).expect("link")) => [false; 3]; "a_link_to_a_file"))]
    #[cfg_attr(unix, test_case(Some(|home| symlink(".jq", home.join(".jq")).expect("link")) => [false; 3]; "a_link_that_nobody_can_follow"))]
    #[test_case(None => [false; 3]; "what_nobody_knows")]
    fn jq_runs_where_the_home_folder_holds(prepare: Option<fn(&Path)>) -> [bool; 3] {
        let neighbors = Neighbors::new();
        let [open, home] = [OPEN, "beside"].map(|folder| neighbors.base.join(folder));
        let home = prepare.map(|prepare| {
            prepare(&home);
            home.to_str().expect("utf-8")
        });
        let program = parse_bash("jq . a.json").expect("program");
        let contexts = assumed_contexts(&program, &open);
        let facts = shell_facts(&program, &contexts);
        let command = &facts.commands[0];
        [
            refusal(&facts, home).is_none(),
            check_commands(&facts, home, &neighbors.permissions).is_ok(),
            confined_read(
                &command.scope,
                &command.globs,
                &command.reads,
                &command.context.expect("context").incoming,
                home,
                &ReadRoots::project(&open),
            ),
        ]
    }

    /// Asserts that Bash prints what is closed for `command`, and that neither
    /// the limit nor the approval check takes the line for a read of `open`.
    #[cfg(target_os = "linux")]
    fn assert_leaves_open(neighbors: &Neighbors, command: &str, reason: &str) {
        let open = neighbors.base.join(OPEN);
        assert!(unasked(command, &open, &ReadRoots::project(&open)).contains(&false));
        assert_limited(neighbors, command, reason);
    }

    /// The same for the limit alone.
    #[cfg(target_os = "linux")]
    fn assert_limited(neighbors: &Neighbors, command: &str, reason: &str) {
        let printed = output_of(command, &neighbors.base.join(OPEN));
        assert!(printed.contains(CLOSED_NOTE), "{printed}");
        let checked = neighbors.check(command);
        assert!(
            matches!(&checked, Err(NotRead::Unproven(refusal)) if refusal.contains(reason)),
            "{checked:?}"
        );
    }

    /// After the first move Bash knows the folder as `y`, and Caudra as `in/y`.
    #[cfg(target_os = "linux")]
    fn two_moves(open: &Path) -> String {
        for folder in ["d", "q", "in", "y", "a/b/c", "closed"] {
            fs::create_dir_all(open.join(folder)).expect("folder");
        }
        for (link, target) in [("in/l", "../d"), ("in/y", "../y"), ("y/s", "../a/b/c")] {
            symlink(target, open.join(link)).expect("link");
        }
        fs::write(open.join("closed").join(NOTES), "").expect("file");
        "cd in/l/../q/../y && cd s/../../../closed && cat notes.md".into()
    }

    #[cfg(target_os = "linux")]
    fn a_move_through_a_process(open: &Path) -> String {
        let base = open.parent().and_then(Path::file_name).expect("name");
        let base = base.display();
        format!("cd /proc/self/cwd/../../{base}/closed && cat notes.md")
    }

    /// Bash can't enter what the text names, so it goes where the disk leads,
    /// from its own folder and not from Caudra's.
    #[cfg(target_os = "linux")]
    fn a_move_to_a_file(open: &Path) -> String {
        let steps = env::current_dir().expect("folder").components().count();
        let [down, up] = ["d", ".."].map(|step| vec![step; steps].join("/"));
        fs::create_dir_all(open.join(&down)).expect("folders");
        let note = open.join(NOTES);
        let note = note.strip_prefix("/").expect("absolute").display();
        let there = open.join(note.to_string());
        fs::create_dir_all(there.parent().expect("folder")).expect("folders");
        symlink(open.with_file_name(CLOSED), there).expect("link");
        format!("cd {down} && cd /proc/self/cwd/{up}/{note} && grep -rh needle")
    }

    #[cfg(target_os = "linux")]
    #[test_case(|_| "cd link/../closed/.. && cat closed/notes.md".into(); "a_move_past_what_only_the_disk_has")]
    #[test_case(two_moves; "two_moves")]
    #[test_case(a_move_through_a_process; "a_move_through_a_process")]
    #[test_case(a_move_to_a_file; "a_move_to_a_file")]
    #[test_case(|_| "cat /proc/s*/cwd/../closed/notes.md".into(); "a_glob_that_matches_a_process")]
    #[test_case(|_| "cat /pro?/self/cwd/../closed/notes.md".into(); "a_glob_ahead_of_a_process")]
    fn a_line_may_not_lead_bash_elsewhere(prepare: fn(&Path) -> String) {
        let neighbors = Neighbors::new();
        let command = prepare(&neighbors.base.join(OPEN));
        assert_leaves_open(&neighbors, &command, SPELL_OUT);
    }

    #[cfg(target_os = "linux")]
    #[test_case("diff notes.md src"; "a_comparison")]
    #[test_case("find src -follow"; "find")]
    #[test_case("ls -RL"; "a_listing")]
    fn a_line_may_not_follow_the_links_in_a_folder(command: &str) {
        let neighbors = Neighbors::new();
        let closed = neighbors.base.join(CLOSED);
        fs::write(closed.join(CLOSED_NOTE), "").expect("file");
        let folder = neighbors.base.join(OPEN).join("src");
        symlink(closed.join(NOTES), folder.join(NOTES)).expect("link");
        symlink(closed, folder.join("theirs")).expect("link");
        assert_leaves_open(&neighbors, command, LEAVING_REFUSAL);
    }

    /// The file `a` is no match for these, so Bash passes the glob itself.
    #[cfg(target_os = "linux")]
    #[test_case("grep -rh needle ./[ab]/"; "one_separator")]
    #[test_case("grep -rh needle ./[ab]//"; "two_separators")]
    fn a_glob_for_folders_may_not_name_a_closed_one(command: &str) {
        let neighbors = Neighbors::new();
        let [open, theirs] = [OPEN, CLOSED].map(|folder| neighbors.base.join(folder));
        fs::write(open.join("a"), "").expect("file");
        symlink(&theirs, open.join("[ab]")).expect("link");

        assert!(output_of(command, &open).contains(CLOSED_NOTE));
        assert_eq!(unasked(command, &open, &ReadRoots::project(&open)), [false]);
        assert_eq!(neighbors.check(command), closed(&theirs, CLOSED_REFUSAL));
    }

    /// A session may read where Caudra runs, but the command runs elsewhere.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_does_not_lead_where_caudra_runs() {
        let neighbors = Neighbors::new();
        let open = neighbors.base.join(OPEN);
        let own = env::current_dir().expect("folder");
        let manifest = "Cargo.toml";
        symlink(neighbors.base.join(CLOSED).join(NOTES), open.join(manifest)).expect("link");
        let command = format!("cat /proc/self/cwd/{manifest}");

        assert!(own.join(manifest).is_file());
        assert_eq!(output_of(&command, &open), CLOSED_NOTE);
        let roots = ReadRoots::project(own).with_checkouts(vec![open.clone()]);
        assert_eq!(unasked(&command, &open, &roots), [false]);
    }

    /// A process that Caudra starts sees another folder there than Caudra.
    #[cfg(target_os = "linux")]
    #[test_case("cat /proc/self/cwd/../closed/notes.md"; "the_folder_it_runs_in")]
    #[test_case("cat /proc/thread-self/cwd/../closed/notes.md"; "that_folder_through_its_thread")]
    #[test_case("cat /dev/fd/../cwd/../closed/notes.md"; "that_folder_through_its_files")]
    #[test_case("cat /proc/net/../cwd/../closed/notes.md"; "that_folder_through_its_network")]
    #[test_case("cd /proc/self/cwd && cat ../closed/notes.md"; "a_move")]
    #[test_case("cat < /proc/self/cwd/../closed/notes.md"; "an_input_redirect")]
    #[test_case("grep -rh needle /proc/self/cwd/../closed/notes.md"; "a_search")]
    #[test_case("cat process.md"; "a_link")]
    #[test_case("git -C /proc/self/cwd/../closed grep --no-index -h needle notes.md"; "git_moved_there")]
    fn a_line_may_not_read_through_a_process(command: &str) {
        let neighbors = Neighbors::new();
        let open = neighbors.base.join(OPEN);
        symlink("/proc/self/cwd/../closed/notes.md", open.join("process.md")).expect("link");

        assert_eq!(output_of(command, &open).trim_end(), CLOSED_NOTE);
        let checked = neighbors.check(command);
        assert!(matches!(checked, Err(NotRead::Closed(_))), "{checked:?}");
    }

    /// Folders in one another in `open`, down to where only a path from `open`
    /// fits, and that path. The link `DEEP_LEVELS` leads there too.
    #[cfg(target_os = "linux")]
    fn deep_folder(open: &Path) -> String {
        let name = "n".repeat(LONGEST_PATH / DEEP_LEVELS - 1);
        let mut folder = open.to_path_buf();
        for level in 1..=DEEP_LEVELS {
            let deeper = folder.join(&name);
            fs::create_dir(&deeper).expect("folder");
            folder = open.join(level.to_string());
            symlink(deeper, &folder).expect("link");
        }
        vec![name; DEEP_LEVELS].join("/")
    }

    #[cfg(target_os = "linux")]
    fn deep_folder_with(open: &Path, closed: &Path) -> String {
        let folder = deep_folder(open);
        let link = open.join(DEEP_LEVELS.to_string()).join("theirs");
        symlink(closed, link).expect("link");
        folder
    }

    #[cfg(target_os = "linux")]
    fn a_glob_that_also_matches_it(open: &Path, closed: &Path, last: &str) -> String {
        deep_folder_with(open, closed);
        let near = open.join(["near"; DEEP_LEVELS].join("/")).join("theirs");
        fs::create_dir_all(&near).expect("folder");
        fs::write(near.join(NOTES), "").expect("file");
        format!("cat {}/{last}", ["n*"; DEEP_LEVELS].join("/"))
    }

    /// What is in front of the colon still fits.
    #[cfg(target_os = "linux")]
    fn a_long_name_with_a_colon(open: &Path, closed: &Path) -> String {
        let folder = deep_folder(open);
        let above = &folder[..folder.rfind('/').expect("folders")];
        let name = format!("a:{}", "b".repeat(LONGEST_NAME - "a:".len()));
        let link = open.join((DEEP_LEVELS - 1).to_string()).join(&name);
        symlink(closed.join(NOTES), link).expect("link");
        format!("cat {above}/{name}")
    }

    #[cfg(target_os = "linux")]
    fn a_checkout_before_a_zero_byte(open: &Path, closed: &Path) -> String {
        let config = format!(
            "[core]\n\trepositoryformatversion = 0\n\tworktree = {}\0\n",
            closed.display()
        );
        fs::write(open.join(".git/config"), config).expect("config");
        fs::write(closed.join(CLOSED_NOTE), "").expect("file");
        "git ls-files -o".into()
    }

    /// The rest of the name leads back to the objects of `open`.
    #[cfg(target_os = "linux")]
    fn objects_before_a_zero_byte(open: &Path, closed: &Path) -> String {
        let id = output_of("git hash-object -w notes.md", closed);
        let info = open.join(".git/objects/info");
        fs::create_dir(&info).expect("folder");
        let objects = format!(
            "{}/.git/objects\0/../../../open/.git/objects",
            closed.display()
        );
        fs::write(info.join("alternates"), objects).expect("alternates");
        format!("git cat-file -p {}", id.trim())
    }

    #[cfg(target_os = "linux")]
    #[test_case(|open, closed| format!("cat {}/theirs/notes.md", deep_folder_with(open, closed)), UNFOLLOWED_REFUSAL; "a_file")]
    #[test_case(|open, closed| { deep_folder_with(open, closed); format!("cat {DEEP_LEVELS}/theirs/notes.md") }, UNFOLLOWED_REFUSAL; "a_file_behind_short_links")]
    #[test_case(|open, closed| format!("git -C {}/theirs grep --no-index -h needle", deep_folder_with(open, closed)), REPOSITORY_REFUSAL; "a_repository")]
    #[test_case(|open, closed| a_glob_that_also_matches_it(open, closed, "theirs/n*"), SPELL_OUT; "a_folder_among_the_matches_of_a_glob")]
    #[test_case(|open, closed| a_glob_that_also_matches_it(open, closed, "t*/notes.md"), SPELL_OUT; "a_folder_that_a_glob_lists")]
    #[test_case(a_long_name_with_a_colon, UNFOLLOWED_REFUSAL; "a_name_with_a_colon")]
    fn a_line_may_not_reach_what_caudra_cannot(prepare: fn(&Path, &Path) -> String, reason: &str) {
        let neighbors = Neighbors::new();
        let [open, closed] = [OPEN, CLOSED].map(|folder| neighbors.base.join(folder));
        let command = prepare(&open, &closed);
        assert_leaves_open(&neighbors, &command, reason);
    }

    /// Git reads a name in its files up to a zero byte.
    #[cfg(target_os = "linux")]
    #[test_case(a_checkout_before_a_zero_byte; "a_checkout")]
    #[test_case(objects_before_a_zero_byte; "objects")]
    fn git_does_not_run_where_a_zero_byte_ends_the_name_of(prepare: fn(&Path, &Path) -> String) {
        let neighbors = Neighbors::new();
        let [open, closed] = [OPEN, CLOSED].map(|folder| neighbors.base.join(folder));
        let command = prepare(&open, &closed);
        assert_limited(&neighbors, &command, REPOSITORY_REFUSAL);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_asks_in_a_folder_caudra_cannot_follow() {
        let neighbors = Neighbors::new();
        let open = neighbors.base.join(OPEN);
        deep_folder(&open);
        let line = format!("cd {DEEP_LEVELS} && ls");
        assert_eq!(
            unasked(&line, &open, &ReadRoots::project(&open)),
            [false, false]
        );
    }

    /// The walls would judge another name than the one the command opens.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_line_may_not_open_a_name_that_is_no_text() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let neighbors = Neighbors::new();
        let odd = neighbors.base.join(OPEN).join("odd");
        fs::create_dir(&odd).expect("folder");
        let link = odd.join(OsStr::from_bytes(b"n\xff"));
        symlink(neighbors.base.join(CLOSED).join(NOTES), link).expect("link");

        assert_eq!(
            neighbors.check("cat odd/n*"),
            Err(NotRead::Unproven(untold("cat odd/n*")))
        );
    }
}
