import { requireOptionalNativeModule } from "expo-modules-core"

import type { QuicModule } from "./protocol"

/** The quic module; null in a build without it. */
export const quic = requireOptionalNativeModule<QuicModule>("CaudraQuic")
