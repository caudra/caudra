import base64
import ctypes
import errno
import fcntl
import hashlib
import json
import os
import re
import stat
import sys
from contextlib import contextmanager
from typing import NamedTuple


MAX_FILE = 65536
MAX_REQUEST = 110 * 1024
MAX_RESPONSE = 1024 * 1024
MAX_ITEMS = 4096
MAX_DATA = 32 * 1024 * 1024
MAX_CHANGES = 300
MAX_PATH = 1024
MAX_DEPTH = 32
DIRECTORY = os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY
FIELDS = {
    "list": {"area"},
    "read": {"area", "path", "token"},
    "write": {"path", "expected", "executable", "content"},
    "mkdir": {"path"},
    "rename": {"path", "token", "to"},
    "remove": {"path", "token"},
    "review": {"paths"},
    "import": {"changes"},
}
CREATE = os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW
RENAME_NOREPLACE = 1
INVALID = "Check the request and try again."
STALE = "The files changed. Refresh the list and review your changes again."
UNSAFE = "This path is private or unsafe to copy."
TOO_LARGE = "The list exceeds the limit of 4,096 entries, 32 MiB of file data or 1 MiB of output."
IMPORT_LIMIT = "Select at most 300 entries and keep the import request under 110 KiB."
EXISTS = "A file or folder already uses that name."
PRIVATE_NAMES = frozenset("""
    .ssh .gnupg .pki .password-store .aws .azure .kube .docker .configstore .terraform.d
    .netrc .authinfo .npmrc .pypirc .yarnrc .yarnrc.yml .git-credentials .git .hg .svn
    .bash_history .zsh_history .lesshst .viminfo .wget-hsts .xauthority .iceauthority
    .xsession-errors .dbus .vnc .mozilla .thunderbird .tor-browser .envrc .direnv
    .cache cache caches __pycache__ node_modules .venv .npm .localstorage .gradle
    .keychain keychains keyrings kwalletd keepassxc 1password bitwarden .op .vault-token
    .bitcoin .ethereum .gpg .gem .cargo-credentials .pulumi .ansible .caudra .caudra-managed .copilot .codex .claude
    credentials credentials.json auth.json hosts.yml kubeconfig gcloud gh glab aws
    chromium chrome google-chrome google-chrome-beta firefox brave-browser bravesoftware
    opera vivaldi microsoft-edge tor-browser thunderbird cookies cookies.sqlite logins.json
    .trash trash sessions history recent recently-used.xbel id_rsa id_dsa id_ecdsa id_ed25519
    documents downloads pictures videos music mail maildir .mail .localstate .signal .slack
""".split())
PRIVATE_NAME = re.compile(
    r"(?:^|[._ -])(?:secrets?|tokens?|credentials?|passwords?|passwd|api[_-]?key|"
    r"private[_-]?key|keyring|history|cookies?|oauth|keychain|sessionstore|cache|auth)(?:[._ -]|$)"
    r"|^\.env(?:$|\.)|\.(?:pem|p12|pfx|key|kdbx?|gpg|asc|jks|keystore|ovpn)$"
)
SECRET = re.compile(
    rb"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----|(?:AKIA|ASIA)[A-Z0-9]{16}"
    rb"|(?:gh[pousr]_|github_pat_|glpat-|xox[baprs]-|sk-|bearer\s+)[\w-]{12,}"
    rb"|(?:password|passwd|secret|token|api[_-]?key|access[_-]?key|authorization)"
    rb"['\"]?\s*[:=]\s*['\"]?[^\s'\"$]+|://[^\s/:]+:[^\s/]+@",
    re.IGNORECASE,
)
SCRIPT = re.compile(r"\.(?:sh|bash|zsh|fish|py|pl|js|rb|desktop|service|timer)$")
STARTUP = {".bashrc", ".bash_login", ".bash_profile", ".profile", ".zlogin", ".zprofile",
           ".zshrc", ".zshenv", ".xprofile", ".xsession", ".xinitrc"}


class Rejected(Exception):
    pass


def require(condition, message=INVALID):
    if not condition:
        raise Rejected(message)


def compact(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode()


def validate(path):
    require(isinstance(path, str) and path and path.isprintable() and "\\" not in path,
            "Use a relative path without control characters or backslashes.")
    parts = path.split("/")
    require(len(parts) <= MAX_DEPTH and len(path.encode()) <= MAX_PATH and
            all(p not in ("", ".", "..") and len(p.encode()) <= 255 for p in parts),
            "Use a shorter relative path without empty names, '.' or '..'.")


def private(name):
    name = name.casefold()
    return name in PRIVATE_NAMES or PRIVATE_NAME.search(name)


def allowed(path):
    validate(path)
    require(not any(private(part) for part in path.split("/")), UNSAFE)


def parents(path):
    while "/" in path:
        path = path.rsplit("/", 1)[0]
        yield path


def stamp(info):
    return (info.st_dev, info.st_ino, info.st_uid, info.st_gid, info.st_mode,
            info.st_nlink, info.st_size, info.st_mtime_ns, info.st_ctime_ns)


class Item(NamedTuple):
    kind: str
    mode: int = 0
    data: bytes = b""
    identity: tuple = ()
    reason: str = ""

    def warning(self, path):
        if self.reason:
            return self.reason
        runnable = self.kind == "file" and (self.mode & 0o111 or self.data.startswith(b"#!"))
        if runnable or SCRIPT.search(path) or path in STARTUP or "autostart" in path.split("/"):
            return "Check what this runs before you share it with new computers."
        if any(part.startswith(".") for part in path.split("/")) or path.endswith((".conf", ".ini", ".toml")):
            return "Check for personal settings, commands and secrets."


def inventory(items, draft=False):
    require(len(items) <= MAX_ITEMS and sum(len(item.data) for item in items.values()) <= MAX_DATA, TOO_LARGE)
    digests = {}
    entries = {}
    for path in sorted(items, reverse=True):
        item = items[path]
        identity = item.identity if draft else ()
        digest = hashlib.sha256(compact([path, item.kind, item.mode, identity]))
        digest.update(item.data)
        digest.update(digests.pop(path, b""))
        parent = path.rpartition("/")[0]
        digests.setdefault(parent, bytearray()).extend(digest.digest())
        entry = dict(path=path, kind=item.kind, size=len(item.data),
                     executable=item.kind == "file" and bool(item.mode & 0o111),
                     token="" if item.reason else digest.hexdigest())
        if warning := item.warning(path):
            entry["warning"] = "Already in Initial home. " + warning if item.reason and not draft else warning
        entries[path] = entry
    return entries


@contextmanager
def directory(path):
    path = os.fspath(path)
    require(path.startswith("/"))
    fd = os.open("/", DIRECTORY)
    try:
        for part in path.split("/")[1:]:
            child = os.open(part, DIRECTORY, dir_fd=fd)
            os.close(fd)
            fd = child
        yield fd
    finally:
        os.close(fd)


def mount_id(fd):
    with open(f"/proc/self/fdinfo/{fd}", "rb") as info:
        for line in info:
            if line.startswith(b"mnt_id:"):
                return int(line.split()[1])
    raise Rejected(UNSAFE)


class Tree:
    def __init__(self, fd, draft=False):
        self.fd = fd
        self.draft = draft
        root = os.fstat(fd)
        self.mount = mount_id(fd)
        self.owner = root.st_uid if draft else os.geteuid()
        require(self.safe(root), UNSAFE)
        self.items = {}
        self.total = 0

    def safe(self, info):
        if info.st_uid != self.owner:
            return False
        mode = info.st_mode
        if not self.draft and mode & 0o7022:
            return False
        needed = 0o400 if self.draft else 0o004
        if stat.S_ISDIR(mode):
            needed |= needed >> 2
        return mode & needed == needed

    @contextmanager
    def parent(self, path):
        allowed(path)
        fd = os.dup(self.fd)
        try:
            parts = path.split("/")
            for name in parts[:-1]:
                child = os.open(name, DIRECTORY, dir_fd=fd)
                os.close(fd)
                fd = child
                require(mount_id(fd) == self.mount and self.safe(os.fstat(fd)), UNSAFE)
            yield fd, parts[-1]
        finally:
            os.close(fd)

    def read(self, fd, name, info):
        if info.st_size > MAX_FILE:
            return Item("excluded", reason="This file exceeds 64 KiB.")
        self.total += info.st_size
        require(self.total <= MAX_DATA, TOO_LARGE)
        pin = os.open(name, os.O_PATH | os.O_NOFOLLOW, dir_fd=fd)
        try:
            require(stamp(os.fstat(pin)) == stamp(info), STALE)
            if mount_id(pin) != self.mount:
                return Item("excluded", reason=UNSAFE)
            source = os.open(f"/proc/self/fd/{pin}", os.O_RDONLY | os.O_NOATIME)
            with os.fdopen(source, "rb") as file:
                data = file.read(MAX_FILE + 1)
            require(len(data) == info.st_size and stamp(os.fstat(pin)) == stamp(info), STALE)
        finally:
            os.close(pin)
        if SECRET.search(data):
            return Item("excluded", reason="This file looks like it contains a secret.")
        return Item("file", info.st_mode & 0o777, data)

    def scan(self, fd=None, prefix=""):
        if fd is None:
            fd = self.fd
        before = stamp(os.fstat(fd))
        with os.scandir(fd) as children:
            for child in children:
                self.visit(fd, child.name, prefix + child.name)
        require(stamp(os.fstat(fd)) == before, STALE)

    def visit(self, fd, name, path, file_only=False):
        if path in self.items:
            return
        validate(path)
        require(len(self.items) < MAX_ITEMS, TOO_LARGE)
        info = os.stat(name, dir_fd=fd, follow_symlinks=False)
        require(not file_only or stat.S_ISREG(info.st_mode), "Choose a regular file to read.")
        self.items[path] = Item("excluded", identity=stamp(info), reason=UNSAFE)
        if private(name) or not self.safe(info):
            return
        if stat.S_ISDIR(info.st_mode):
            child = os.open(name, DIRECTORY, dir_fd=fd)
            try:
                require(stamp(os.fstat(child)) == stamp(info), STALE)
                if mount_id(child) != self.mount:
                    return
                self.scan(child, path + "/")
            finally:
                os.close(child)
            item = Item("directory", info.st_mode & 0o777)
        elif stat.S_ISREG(info.st_mode) and info.st_nlink == 1:
            item = self.read(fd, name, info)
        else:
            return
        require(stamp(os.stat(name, dir_fd=fd, follow_symlinks=False)) == stamp(info), STALE)
        self.items[path] = item._replace(identity=stamp(info))

    def load(self, path, file_only=False):
        if path not in self.items:
            with self.parent(path) as (fd, name):
                self.visit(fd, name, path, file_only)
        return self.items[path]

    def confirm(self):
        for path, item in self.items.items():
            if not item.reason:
                with self.parent(path) as (fd, name):
                    verify(fd, name, item)


def selected(paths):
    require(isinstance(paths, list) and paths)
    require(len(paths) <= MAX_CHANGES, IMPORT_LIMIT)
    for path in paths:
        allowed(path)
    require(len(set(paths)) == len(paths))
    return sorted(paths)


def change(entry, destination):
    row = {key: value for key, value in entry.items() if key not in ("token", "executable")}
    return dict(row, source=entry["token"], destination=destination and destination["token"])


def review(source, initial, paths):
    for path in selected(paths):
        source.load(path)
    expanded = set(source.items)
    for path in paths:
        for parent in parents(path):
            if parent not in initial.items:
                expanded.add(parent)
                source.load(parent)
    entries = inventory(source.items, True)
    existing = inventory(initial.items)
    changes, exclusions = [], []
    for path in sorted(expanded):
        entry = entries[path]
        if entry["kind"] == "excluded":
            exclusions.append(entry)
            continue
        check_parents(initial.items, path, implicit=True)
        destination = existing.get(path)
        require(not destination or destination["kind"] == entry["kind"],
                "A destination has a different type or cannot be replaced.")
        changes.append(change(entry, destination))
    require(len(changes) <= MAX_CHANGES and len(compact(dict(action="import", changes=changes))) <= MAX_REQUEST,
            IMPORT_LIMIT)
    return dict(changes=changes, exclusions=exclusions)


def check_parents(items, path, implicit=False):
    for parent in parents(path):
        if implicit and parent not in items:
            continue
        require(parent in items and items[parent].kind == "directory", "Choose an existing, writable folder.")


def new_file(data, executable, mode=0o644):
    require(type(executable) is bool)
    require(len(data) <= MAX_FILE, "Files must be 64 KiB or smaller.")
    require(not SECRET.search(data), "Remove secrets from this file before saving it.")
    return Item("file", (mode & 0o200) | (0o555 if executable else 0o444), data)


def imported(source, initial, changes):
    require(isinstance(changes, list) and all(isinstance(row, dict) for row in changes))
    paths = selected([row["path"] for row in changes])
    for path in paths:
        source.load(path)
    entries = inventory(source.items, True)
    existing = inventory(initial.items)
    updates = {}
    for row in changes:
        path = row["path"]
        entry = entries[path]
        destination = existing.get(path)
        require(entry["kind"] != "excluded" and (not destination or destination["kind"] == entry["kind"]), STALE)
        require(type(row["size"]) is int and row == change(entry, destination), STALE)
        check_parents(initial.items, path, implicit=True)
        for parent in parents(path):
            if parent not in initial.items:
                updates[parent] = Item("directory", 0o755)
        if entry["kind"] == "file":
            item = source.items[path]
            updates[path] = new_file(item.data, entry["executable"], item.mode)
        elif not destination:
            updates[path] = Item("directory", 0o755)
    source.confirm()
    initial.confirm()
    for path in updates.keys() - initial.items.keys():
        if "/" not in path or path.rpartition("/")[0] in initial.items:
            with initial.parent(path) as (fd, name):
                verify(fd, name, None)
    return updates


def listing(items, draft=False):
    entries = inventory(items, draft)
    result = dict(entries=[entries[path] for path in sorted(entries)])
    require(len(compact(result)) <= MAX_RESPONSE, TOO_LARGE)
    return result


def verify(fd, name, old):
    try:
        info = os.stat(name, dir_fd=fd, follow_symlinks=False)
    except FileNotFoundError:
        require(not old, STALE)
        return
    require(old and old.identity == stamp(info), STALE)


def move_new(src, name, dst, target):
    rename = ctypes.CDLL(None, use_errno=True).renameat2
    if rename(src, os.fsencode(name), dst, os.fsencode(target), RENAME_NOREPLACE):
        error = ctypes.get_errno()
        require(error != errno.EEXIST, EXISTS)
        raise OSError(error, os.strerror(error))


def install(initial, updates):
    result = listing(initial.items | updates)
    for path in sorted(updates):
        item = updates[path]
        with initial.parent(path) as (fd, name):
            if item.kind == "directory":
                os.mkdir(name, item.mode, dir_fd=fd)
                child = os.open(name, DIRECTORY, dir_fd=fd)
                try:
                    os.fchmod(child, item.mode)
                finally:
                    os.close(child)
                continue
            temp = ".caudra-" + os.urandom(16).hex()
            file = os.open(temp, CREATE, 0o600, dir_fd=fd)
            try:
                with os.fdopen(file, "wb") as stream:
                    stream.write(item.data)
                    stream.flush()
                    os.fchmod(file, item.mode)
                if path in initial.items:
                    verify(fd, name, initial.items[path])
                    os.replace(temp, name, src_dir_fd=fd, dst_dir_fd=fd)
                else:
                    move_new(fd, temp, fd, name)
            except BaseException:
                os.unlink(temp, dir_fd=fd)
                raise
    return result


def edit(initial, request):
    action, path = request["action"], request["path"]
    allowed(path)
    items = initial.items
    check_parents(items, path)
    old = items.get(path)
    if action == "mkdir":
        require(not old, EXISTS)
        return install(initial, {path: Item("directory", 0o755)})
    token = inventory(items)[path]["token"] if old else None
    if action == "write":
        require(not old or old.kind == "file", UNSAFE)
        require(request["expected"] == token, STALE)
        data = base64.b64decode(request["content"], validate=True)
        return install(initial, {path: new_file(data, request["executable"], old.mode if old else 0o644)})
    require(token and request["token"] == token, STALE)
    subtree = {p: item for p, item in items.items() if p == path or p.startswith(path + "/")}
    require(not any(item.reason for item in subtree.values()), UNSAFE)
    remaining = {p: item for p, item in items.items() if p not in subtree}
    if action == "rename":
        to = request["to"]
        allowed(to)
        require(to not in items, EXISTS)
        check_parents(remaining, to)
        for p, item in subtree.items():
            target = to + p[len(path):]
            allowed(target)
            remaining[target] = item
        result = listing(remaining)
        with initial.parent(path) as (src, name), initial.parent(to) as (dst, target):
            verify(src, name, old)
            move_new(src, name, dst, target)
        return result
    result = listing(remaining)
    for p in sorted(subtree, reverse=True):
        with initial.parent(p) as (fd, name):
            item = subtree[p]
            if item.kind == "directory":
                info = os.stat(name, dir_fd=fd, follow_symlinks=False)
                require(stamp(info)[:2] == item.identity[:2], STALE)
                os.rmdir(name, dir_fd=fd)
            else:
                verify(fd, name, item)
                os.unlink(name, dir_fd=fd)
    return result


def dispatch(initial, draft, request):
    require(isinstance(request, dict) and len(compact(request)) <= MAX_REQUEST)
    action = request["action"]
    require(request.keys() - {"action"} == FIELDS[action])
    if action in ("list", "read"):
        area = request["area"]
        require(area in ("initial", "draft"))
        with directory(draft if area == "draft" else initial) as fd:
            if area == "initial":
                fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
            tree = Tree(fd, area == "draft")
            if action == "list":
                tree.scan()
                return listing(tree.items, tree.draft)
            path = request["path"]
            item = tree.load(path, file_only=True)
            require(item.kind == "file", UNSAFE)
            require(inventory(tree.items, tree.draft)[path]["token"] == request["token"], STALE)
            return dict(content=base64.b64encode(item.data).decode())
    with directory(initial) as fd:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        tree = Tree(fd)
        tree.scan()
        if action in ("review", "import"):
            with directory(draft) as source:
                home = Tree(source, True)
                if action == "review":
                    return review(home, tree, request["paths"])
                return install(tree, imported(home, tree, request["changes"]))
        return edit(tree, request)


def handle(initial, draft, request):
    try:
        result = dispatch(initial, draft, request)
        require(len(compact(result)) <= MAX_RESPONSE, TOO_LARGE)
        return result
    except Rejected as error:
        return dict(error=str(error))
    except (ValueError, KeyError, TypeError, RecursionError):
        return dict(error=INVALID)
    except OSError:
        return dict(error="Cannot access these files. Refresh the list and try again.")


def main():
    try:
        output, user = sys.argv[1:]
        require(re.fullmatch(r"/dev/shm/caudra-home-[A-Za-z0-9_-]+", output))
        require(re.fullmatch(r"[a-z_][a-z0-9_-]{0,31}", user))
        fd = os.open(output, CREATE, 0o600)
        with os.fdopen(fd, "wb") as stream:
            raw = sys.stdin.buffer.read(MAX_REQUEST + 1)
            try:
                request = json.loads(raw) if len(raw) <= MAX_REQUEST else None
            except (ValueError, RecursionError):
                request = None
            stream.write(compact(handle("/etc/skel", f"/home/{user}", request)))
    except Exception:
        sys.exit(1)


if __name__ == "__main__":
    main()
