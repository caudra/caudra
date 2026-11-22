import { LogBox } from "react-native"

const REQUIRE_CYCLE = "Require cycle:"

/** The web typecheck rejects new import cycles in the shared core, so the
 * known ones need no dev toast over the bottom of the screen. Imported first,
 * before any module that warns of one. */
LogBox.ignoreLogs([REQUIRE_CYCLE])
