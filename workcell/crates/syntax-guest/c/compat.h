/* Force-included into every C file the guest compiles. Some scanners use these
 * without including a header from tree-sitter's wasm libc subset, which lacks
 * them. Defining them here keeps every symbol resolved inside the module. */
#ifndef WORKCELL_SYNTAX_GUEST_COMPAT_H_
#define WORKCELL_SYNTAX_GUEST_COMPAT_H_

#include <wchar.h>

#define static_assert _Static_assert

static inline int isdigit(int c) { return c >= '0' && c <= '9'; }

__attribute__((noreturn)) static inline void exit(int status) {
  (void)status;
  __builtin_trap();
}

#endif
