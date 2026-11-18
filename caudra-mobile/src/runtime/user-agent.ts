import Constants from "expo-constants"
import { Platform } from "react-native"

const PRODUCT = "Caudra"
const UNKNOWN_VERSION = "0"
const ANDROID = "Android"
const IOS = "iOS"
const IPAD_IDIOM = "pad"
const IPAD = "iPad"
const IPHONE = "iPhone"

function system(): string {
  if (Platform.OS === "android") return `${ANDROID}; ${Platform.constants.Model}`
  if (Platform.OS === "ios") return `${IOS}; ${Platform.constants.interfaceIdiom === IPAD_IDIOM ? IPAD : IPHONE}`
  return Platform.OS
}

/** `Caudra/<version> (Android|iOS; <model>)`, which the server names the device by in its list. */
export const USER_AGENT = `${PRODUCT}/${Constants.expoConfig?.version ?? UNKNOWN_VERSION} (${system()})`
