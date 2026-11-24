import { LogBox } from "react-native"

const REQUIRE_CYCLE = "Require cycle:"
const DOM_PROPS_BEFORE_VIEW = "DomWebView.injectJavaScript' has been rejected"

/** Known, harmless logs that need no dev toast over the bottom of the screen, which also hides buttons from
 * Maestro. Imported first, before any module that logs one.
 *
 * - The web typecheck rejects new import cycles in the shared core, so the known ones are expected.
 * - Expo pushes a DOM component's props into its WebView before the native view exists, and sends them again
 *   once the WebView is ready. */
LogBox.ignoreLogs([REQUIRE_CYCLE, DOM_PROPS_BEFORE_VIEW])
