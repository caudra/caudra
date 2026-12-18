import { useLocalSearchParams } from "expo-router"

import { ServerSettings } from "~/settings/server"

export default function ServerSettingsScreen() {
  const { id } = useLocalSearchParams<{ id: string }>()
  return <ServerSettings id={id} />
}
