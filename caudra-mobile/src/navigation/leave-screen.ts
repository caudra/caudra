import { useNavigation } from "expo-router"
import { CommonActions, useRoute } from "expo-router/react-navigation"

/** Takes the shown screen out of its stack and keeps the screens it opened, so Back passes over it. */
export function useLeaveScreen(): () => void {
  const navigation = useNavigation()
  const { key } = useRoute()
  return () => {
    const state = navigation.getState()
    if (state === undefined) return
    const routes = state.routes.filter((route) => route.key !== key)
    navigation.dispatch(CommonActions.reset({ ...state, routes, index: routes.length - 1 }))
  }
}
