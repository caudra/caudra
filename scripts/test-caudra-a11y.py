#!/usr/bin/env python3
"""The desktop image's accessibility helper, run against a fake X server: what `--windows`
lists and how it bounds it, and that no arguments still write the version 3 tree."""

import ast
import contextlib
import importlib.abc
import importlib.machinery
import importlib.util
import io
import json
import sys
import types
import unittest
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import Any
from unittest import mock

HELPER = (
    Path(__file__).resolve().parent.parent
    / "computer-images"
    / "desktop-ubuntu"
    / "caudra-a11y"
)
ANY_PROPERTY_TYPE = 0
IS_VIEWABLE = 2
IS_UNMAPPED = 0
ROOT = 1
SCREEN = (1280, 800)
TITLE_BAR = 24
BORDER = 2
CURRENT = 0
OTHER = 1
STICKY = 0xFFFFFFFF
EDITOR = 0x400001
DIALOG = 0x400011
TERMINAL = 0x500001
NOTIFY = 0x600001
MENU = 0x700001
TOOLTIP = 0x800001
PANEL = 0x900001
EDITOR_PID = 4242
POINTER = (412, 300)
SESSION = "3f9a"
LONG_TITLE_CHARS = 600
WIDE = "€"
MANY = 70
BLOCKED = ("pyatspi", "gi")
TREE_KEYS = {
    "version",
    "window",
    "app",
    "elements",
    "visited",
    "kept",
    "truncated",
    "moved",
    "errors",
    "walk_ms",
}

Value = Any
Rect = tuple[int, int, int, int]
Place = Rect | Callable[[], Rect]


class XError(Exception):
    pass


class Window:
    """One window of the fake server, its properties named, not interned."""

    def __init__(
        self,
        server: "Display",
        xid: int,
        rect: Place,
        parent: "Window | None" = None,
        props: dict[str, Value] | None = None,
        override: bool = False,
        mapped: bool = True,
    ) -> None:
        self.server = server
        self.id = xid
        self.rect = rect
        self.parent = parent
        self.props = props or {}
        self.override = override
        self.mapped = mapped
        self.children: list[Window] = []
        if parent is not None:
            parent.children.append(self)
        server.windows[xid] = self

    def get_full_property(self, atom: int, kind: int) -> types.SimpleNamespace | None:
        value = self.props.get(self.server.names[atom])
        if callable(value):
            value = value()
        if value is None:
            return None
        if isinstance(value, str):
            value = value.encode()
        elif isinstance(value, list) and value and isinstance(value[0], str):
            value = [self.server.intern_atom(name) for name in value]
        return types.SimpleNamespace(value=value)

    def get_geometry(self) -> types.SimpleNamespace:
        x, y, width, height = self.rect if isinstance(self.rect, tuple) else self.rect()
        return types.SimpleNamespace(
            x=x, y=y, width=width, height=height, border_width=0
        )

    def query_tree(self) -> types.SimpleNamespace:
        return types.SimpleNamespace(parent=self.parent, children=list(self.children))

    def get_attributes(self) -> types.SimpleNamespace:
        state = IS_VIEWABLE if self.mapped else IS_UNMAPPED
        return types.SimpleNamespace(map_state=state, override_redirect=self.override)

    def translate_coords(self, src: "Window", x: int, y: int) -> types.SimpleNamespace:
        at, win = [0, 0], self
        while win is not None:
            geometry = win.get_geometry()
            at[0] += geometry.x
            at[1] += geometry.y
            win = win.parent
        return types.SimpleNamespace(x=x - at[0], y=y - at[1])

    def query_pointer(self) -> types.SimpleNamespace:
        return types.SimpleNamespace(root_x=POINTER[0], root_y=POINTER[1])


class Gone:
    """A window that closed after its id was listed."""

    def __getattr__(self, name: str) -> Callable[..., Value]:
        def fail(*_: Value) -> Value:
            raise XError

        return fail


class Display:
    def __init__(self) -> None:
        self.atoms: dict[str, int] = {}
        self.names: dict[int, str] = {}
        self.windows: dict[int, Window] = {}
        self.root = Window(self, ROOT, (0, 0, *SCREEN))

    def intern_atom(self, name: str) -> int:
        if name not in self.atoms:
            self.atoms[name] = len(self.atoms) + 1
            self.names[self.atoms[name]] = name
        return self.atoms[name]

    def screen(self) -> types.SimpleNamespace:
        return types.SimpleNamespace(root=self.root)

    def create_resource_object(self, kind: str, xid: int) -> Window | Gone:
        return self.windows.get(xid, Gone())

    def client(
        self,
        xid: int,
        title: str,
        rect: tuple[int, int, int, int] = (100, 100, 400, 300),
        **props: Value,
    ) -> Window:
        """A managed window in a frame with a title bar and a border."""
        x, y, width, height = rect
        frame = Window(
            self,
            xid + 0x10000000,
            (x, y, width + 2 * BORDER, height + TITLE_BAR + BORDER),
            parent=self.root,
        )
        named = {
            "_NET_WM_NAME": title,
            "WM_CLASS": "mousepad\0Mousepad\0",
            "_NET_WM_PID": [EDITOR_PID],
            "_NET_WM_DESKTOP": [CURRENT],
            "_NET_WM_WINDOW_TYPE": ["_NET_WM_WINDOW_TYPE_NORMAL"],
        }
        named.update(props)
        return Window(
            self, xid, (BORDER, TITLE_BAR, width, height), parent=frame, props=named
        )

    def popup(self, xid: int, kind: str, mapped: bool = True) -> Window:
        return Window(
            self,
            xid,
            (960, 40, 300, 80),
            parent=self.root,
            props={"_NET_WM_WINDOW_TYPE": [f"_NET_WM_WINDOW_TYPE_{kind}"]},
            override=True,
            mapped=mapped,
        )

    def manage(self, *stacking: int, active: int | None = None) -> None:
        """Lists `stacking`, bottom first, as the window manager's clients."""
        self.root.props.update(
            {
                "_NET_CLIENT_LIST_STACKING": list(stacking),
                "_NET_ACTIVE_WINDOW": [active or 0],
                "_NET_CURRENT_DESKTOP": [CURRENT],
                "_NET_NUMBER_OF_DESKTOPS": [2],
                "_NET_DESKTOP_NAMES": "Workspace 1\0Workspace 2\0",
                "_CAUDRA_X_SESSION": SESSION,
            }
        )


def module(name: str, **attributes: Value) -> types.ModuleType:
    made = types.ModuleType(name)
    vars(made).update(attributes)
    return made


def fake_xlib(server: "Display") -> dict[str, types.ModuleType]:
    x = module("Xlib.X", AnyPropertyType=ANY_PROPERTY_TYPE, IsViewable=IS_VIEWABLE)
    error = module("Xlib.error", XError=XError)
    shown = module("Xlib.display", Display=lambda: server)
    xlib = module("Xlib", X=x, display=shown, error=error)
    return {"Xlib": xlib, "Xlib.X": x, "Xlib.display": shown, "Xlib.error": error}


def fake_atspi() -> dict[str, types.ModuleType]:
    repository = module(
        "gi.repository",
        Atspi=types.SimpleNamespace(set_timeout=lambda *_: None),
        GLib=types.SimpleNamespace(Error=type("Error", (Exception,), {})),
    )
    return {
        "pyatspi": module("pyatspi", __getattr__=lambda name: name),
        "gi": module("gi", repository=repository),
        "gi.repository": repository,
    }


class Refused(importlib.abc.MetaPathFinder):
    """Fails any import of AT-SPI's modules."""

    def find_spec(self, name: str, path: Value, target: Value = None) -> None:
        if name.split(".")[0] in BLOCKED:
            raise ImportError(name)


def load_helper() -> types.ModuleType:
    """The helper as a module, with no bytecode written beside it."""
    loader = importlib.machinery.SourceFileLoader("caudra_a11y", str(HELPER))
    spec = importlib.util.spec_from_loader("caudra_a11y", loader)
    assert spec is not None
    helper = importlib.util.module_from_spec(spec)
    with mock.patch.object(sys, "dont_write_bytecode", True):
        loader.exec_module(helper)
    return helper


@contextlib.contextmanager
def helper_on(
    server: Display, extra: dict[str, types.ModuleType]
) -> Iterator[types.ModuleType]:
    with mock.patch.dict(sys.modules, fake_xlib(server) | extra):
        yield load_helper()


def windows_of(server: Display) -> dict[str, Value]:
    """What `--windows` writes for `server`, with AT-SPI's modules refused."""
    out = io.StringIO()
    with (
        helper_on(server, {}) as helper,
        mock.patch.object(sys, "meta_path", [Refused(), *sys.meta_path]),
        mock.patch.object(sys, "stdout", out),
    ):
        for name in BLOCKED:
            sys.modules.pop(name, None)
        helper.main([helper.WINDOWS_FLAG])
        assert not any(name in sys.modules for name in BLOCKED)
    written = json.loads(out.getvalue())
    assert written["version"] == helper.WINDOWS_VERSION
    return written["screen"]


def by_id(screen: dict[str, Value]) -> dict[int, dict[str, Value]]:
    return {client["xid"]: client for client in screen["clients"]}


class WindowsTest(unittest.TestCase):
    def test_lists_the_clients_topmost_first_with_the_root_s_state(self) -> None:
        server = Display()
        server.client(EDITOR, "notes.txt - Mousepad")
        server.client(DIALOG, "Save As", WM_TRANSIENT_FOR=[EDITOR], WM_HINTS=[1 << 8])
        server.manage(EDITOR, DIALOG, active=DIALOG)
        screen = windows_of(server)
        self.assertEqual([c["xid"] for c in screen["clients"]], [DIALOG, EDITOR])
        dialog = screen["clients"][0]
        self.assertEqual(dialog["transient_for"], EDITOR)
        self.assertTrue(dialog["urgent"])
        self.assertEqual(dialog["class"], "mousepad")
        self.assertEqual(dialog["pid"], EDITOR_PID)
        self.assertEqual(screen["active"], DIALOG)
        self.assertEqual(screen["size"], list(SCREEN))
        self.assertEqual(screen["pointer"], list(POINTER))
        self.assertEqual(screen["names"], ["Workspace 1", "Workspace 2"])
        self.assertEqual(screen["session"], SESSION)
        self.assertFalse(screen["moving"])

    def test_bounds_hold_the_frame(self) -> None:
        server = Display()
        server.client(EDITOR, "notes", (100, 100, 400, 300))
        server.manage(EDITOR)
        (editor,) = windows_of(server)["clients"]
        self.assertEqual(
            editor["bounds"], [100, 100, 400 + 2 * BORDER, 300 + TITLE_BAR + BORDER]
        )

    def test_a_client_side_shadow_is_left_out(self) -> None:
        server = Display()
        server.client(
            EDITOR, "Chrome", (100, 100, 400, 300), _GTK_FRAME_EXTENTS=[10, 10, 8, 12]
        )
        server.manage(EDITOR)
        (editor,) = windows_of(server)["clients"]
        self.assertEqual(
            editor["bounds"],
            [110, 108, 400 + 2 * BORDER - 20, 300 + TITLE_BAR + BORDER - 20],
        )

    def test_an_unframed_window_counts_its_frame_extents(self) -> None:
        server = Display()
        Window(
            server,
            EDITOR,
            (100, 100, 400, 300),
            parent=server.root,
            props={"_NET_FRAME_EXTENTS": [2, 2, 24, 2], "_NET_WM_DESKTOP": [CURRENT]},
        )
        server.manage(EDITOR)
        (editor,) = windows_of(server)["clients"]
        self.assertEqual(editor["bounds"], [98, 76, 404, 326])

    def test_other_workspace_windows_are_kept_without_bounds(self) -> None:
        server = Display()
        server.client(EDITOR, "notes", _NET_WM_DESKTOP=[OTHER])
        server.client(TERMINAL, "Terminal", _NET_WM_DESKTOP=[STICKY])
        server.manage(EDITOR, TERMINAL)
        clients = by_id(windows_of(server))
        self.assertEqual(clients[EDITOR]["desktop"], OTHER)
        self.assertIsNone(clients[EDITOR]["bounds"])
        self.assertIsNotNone(clients[TERMINAL]["bounds"])

    def test_a_hidden_window_has_no_bounds(self) -> None:
        server = Display()
        server.client(EDITOR, "notes", _NET_WM_STATE=["_NET_WM_STATE_HIDDEN"])
        server.manage(EDITOR)
        (editor,) = windows_of(server)["clients"]
        self.assertEqual(editor["states"], ["hidden"])
        self.assertIsNone(editor["bounds"])

    def test_states_are_reported_as_set(self) -> None:
        server = Display()
        server.client(
            EDITOR,
            "notes",
            _NET_WM_STATE=["_NET_WM_STATE_MAXIMIZED_VERT", "_NET_WM_STATE_SKIP_PAGER"],
        )
        server.manage(EDITOR)
        (editor,) = windows_of(server)["clients"]
        self.assertEqual(editor["states"], ["maximized_vert"])

    def test_panels_and_the_desktop_are_left_out(self) -> None:
        server = Display()
        server.client(
            PANEL, "xfce4-panel", _NET_WM_WINDOW_TYPE=["_NET_WM_WINDOW_TYPE_DOCK"]
        )
        server.client(EDITOR, "notes")
        server.manage(PANEL, EDITOR)
        self.assertEqual(list(by_id(windows_of(server))), [EDITOR])

    def test_unframed_notifications_and_menus_show_and_tooltips_do_not(self) -> None:
        server = Display()
        server.client(EDITOR, "notes")
        server.popup(NOTIFY, "NOTIFICATION")
        server.popup(MENU, "POPUP_MENU")
        server.popup(TOOLTIP, "TOOLTIP")
        server.popup(MENU + 1, "DROPDOWN_MENU", mapped=False)
        server.manage(EDITOR)
        clients = by_id(windows_of(server))
        self.assertEqual(list(clients), [MENU, NOTIFY, EDITOR])
        self.assertEqual(clients[NOTIFY]["type"], "notification")
        self.assertFalse(clients[NOTIFY]["managed"])
        self.assertEqual(clients[NOTIFY]["bounds"], [960, 40, 300, 80])

    def test_a_notification_the_window_manager_lists_shows_once(self) -> None:
        server = Display()
        server.popup(NOTIFY, "NOTIFICATION")
        server.manage(NOTIFY)
        self.assertEqual([c["xid"] for c in windows_of(server)["clients"]], [NOTIFY])

    def test_a_window_gone_meanwhile_is_skipped(self) -> None:
        server = Display()
        server.client(EDITOR, "notes")
        server.manage(EDITOR, TERMINAL)
        self.assertEqual(list(by_id(windows_of(server))), [EDITOR])

    def test_a_retitled_window_is_not_moving(self) -> None:
        server = Display()
        titles = iter(f"12:0{minute}" for minute in range(10))
        server.client(EDITOR, "clock", _NET_WM_NAME=lambda: next(titles))
        server.manage(EDITOR)
        self.assertFalse(windows_of(server)["moving"])

    def test_a_window_that_moves_between_the_reads_is_moving(self) -> None:
        server = Display()
        editor = server.client(EDITOR, "notes")
        assert editor.parent is not None
        places = iter((x, 100, 404, 326) for x in range(100, 200))
        editor.parent.rect = lambda: next(places)
        server.manage(EDITOR)
        self.assertTrue(windows_of(server)["moving"])

    def test_a_restack_between_the_reads_is_moving(self) -> None:
        server = Display()
        server.client(EDITOR, "notes")
        server.client(TERMINAL, "Terminal")
        server.manage(EDITOR, TERMINAL)
        orders = iter([[EDITOR, TERMINAL], [TERMINAL, EDITOR]])
        server.root.props["_NET_CLIENT_LIST_STACKING"] = lambda: next(orders)
        self.assertTrue(windows_of(server)["moving"])

    def test_clients_titles_and_output_are_capped(self) -> None:
        server = Display()
        for index in range(MANY):
            server.client(EDITOR + index, WIDE * LONG_TITLE_CHARS)
        server.manage(*(EDITOR + index for index in range(MANY)))
        with helper_on(Display(), {}) as helper:
            cap, title_cap, output_cap = (
                helper.MAX_CLIENTS,
                helper.MAX_TITLE,
                helper.MAX_WINDOWS_OUTPUT,
            )
        screen = windows_of(server)
        self.assertTrue(screen["truncated"])
        self.assertLess(len(screen["clients"]), cap)
        self.assertTrue(all(len(c["title"]) == title_cap for c in screen["clients"]))
        written = json.dumps(
            {"version": 4, "screen": screen}, ensure_ascii=False, separators=(",", ":")
        )
        self.assertLessEqual(len(written.encode()), output_cap)

    def test_more_clients_than_the_cap_are_cut_to_it(self) -> None:
        server = Display()
        for index in range(MANY):
            server.client(EDITOR + index, "w")
        server.manage(*(EDITOR + index for index in range(MANY)))
        with helper_on(Display(), {}) as helper:
            cap = helper.MAX_CLIENTS
        screen = windows_of(server)
        self.assertEqual(len(screen["clients"]), cap)
        self.assertTrue(screen["truncated"])
        self.assertEqual(screen["clients"][0]["xid"], EDITOR + MANY - 1)


class TreeTest(unittest.TestCase):
    def test_no_arguments_write_the_version_3_tree(self) -> None:
        server = Display()
        out = io.StringIO()
        with (
            helper_on(server, fake_atspi()) as helper,
            mock.patch.object(sys, "stdout", out),
        ):
            helper.main([])
        written = json.loads(out.getvalue())
        self.assertEqual(set(written), TREE_KEYS)
        self.assertEqual(written["version"], 3)

    def test_no_function_or_class_hides_another_of_its_name(self) -> None:
        body = ast.parse(HELPER.read_text()).body
        names = [
            node.name
            for node in body
            if isinstance(node, (ast.FunctionDef, ast.ClassDef))
        ]
        self.assertEqual([name for name in names if names.count(name) > 1], [])

    def test_unknown_arguments_are_refused(self) -> None:
        with (
            helper_on(Display(), {}) as helper,
            mock.patch.object(sys, "stderr", io.StringIO()),
            self.assertRaises(SystemExit) as exited,
        ):
            helper.main(["--tree"])
        self.assertEqual(exited.exception.code, helper.USAGE_EXIT)


if __name__ == "__main__":
    unittest.main()
