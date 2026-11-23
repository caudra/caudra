import { Switch as NativeSwitch, type SwitchProps } from "react-native"
import { useCSSVariable } from "uniwind"

const TRACK_OFF = "--input"
const TRACK_ON = "--primary"
const THUMB_OFF = "--muted-foreground"
const THUMB_ON = "--primary-foreground"

/** A switch in the theme's colors rather than the platform accent. */
export function Switch(props: Omit<SwitchProps, "trackColor" | "thumbColor" | "ios_backgroundColor">) {
  const [off, on, thumbOff, thumbOn] = useCSSVariable([TRACK_OFF, TRACK_ON, THUMB_OFF, THUMB_ON]).map(String)
  return <NativeSwitch {...props} trackColor={{ false: off, true: on }} thumbColor={props.value ? thumbOn : thumbOff} ios_backgroundColor={off} />
}
