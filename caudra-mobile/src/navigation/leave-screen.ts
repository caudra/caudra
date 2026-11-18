import { useNavigation } from "expo-router"
import { StackActions, useRoute } from "expo-router/react-navigation"

/**
 * Takes the shown screen out of its stack and keeps the screens it opened, so Back passes over it. The stack
 * removes it when the action runs, so a navigation dispatched just before and not yet shown stays.
 */
export function useLeaveScreen(): () => void {
  const navigation = useNavigation()
  const { key } = useRoute()
  return () => {
    const stack = navigation.getState()?.key
    if (stack !== undefined) navigation.dispatch({ ...StackActions.pop(), source: key, target: stack })
  }
}
