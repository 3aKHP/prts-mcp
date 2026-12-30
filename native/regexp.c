/* LicenseRef-MITNC-1.0. Standalone ECMAScript regexp bridge; no JavaScript VM is linked. */
#include <stdlib.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include "cutils.h"
#include "libregexp.h"

#define DEF(name, size) OP_##name,
enum {
#include "libregexp-opcode.h"
};
#undef DEF

/* Use the real call stack: ASan may place address-taken locals on its fake stack. */
#if defined(_MSC_VER)
#include <intrin.h>
#endif
static uintptr_t stack_position(void) {
#if defined(_MSC_VER)
    return (uintptr_t)_AddressOfReturnAddress();
#else
    return (uintptr_t)__builtin_frame_address(0);
#endif
}

#define REGEX_HEAP_LIMIT (16u * 1024 * 1024)
#define PRTS_RE_HEAP_LIMIT (-4) /* distinct from LRE_RET_* */

/* Include the header in the charge and preserve malloc's alignment. The
   returned bytecode can outlive RegexCall, so never store a pointer to it. */
typedef union {
    max_align_t alignment;
    size_t bytes;
} RegexAllocation;

/* Each synchronous entry records its own stack origin, including worker threads. */
typedef struct {
    uintptr_t stack_origin;
    int (*cancel)(void *);
    void *cancel_opaque;
    size_t heap_used;
    size_t heap_limit;
    bool heap_exhausted;
} RegexCall;
bool lre_check_stack_overflow(void *opaque, size_t extra) {
    uintptr_t origin = ((RegexCall *)opaque)->stack_origin;
    uintptr_t position = stack_position();
    size_t distance = origin > position ? origin - position : position - origin;
    return extra > 256 * 1024 || distance > 256 * 1024 - extra;
}
int lre_check_timeout(void *opaque) {
    RegexCall *call = (RegexCall *)opaque;
    return call->cancel ? call->cancel(call->cancel_opaque) : 0;
}
void *lre_realloc(void *opaque, void *ptr, size_t size) {
    RegexCall *call = opaque;
    RegexAllocation *old = ptr ? (RegexAllocation *)ptr - 1 : NULL;
    size_t retained = call->heap_used - (old ? old->bytes : 0);
    if (!size) {
        free(old);
        call->heap_used = retained;
        return NULL;
    }
    size_t available = call->heap_limit - retained;
    if (available < sizeof(*old) || size > available - sizeof(*old)) {
        call->heap_exhausted = true;
        return NULL;
    }
    size_t bytes = sizeof(*old) + size;
    RegexAllocation *block = realloc(old, bytes);
    if (!block) return NULL; /* old block and accounting remain intact */
    block->bytes = bytes;
    call->heap_used = retained + bytes;
    return block + 1;
}
uint8_t *prts_re_compile(const char *pattern, size_t length, int flags,
                        int *length_out, char *error, int error_length,
                        int (*cancel)(void *), void *cancel_opaque) {
    RegexCall call = { stack_position(), cancel, cancel_opaque, 0, REGEX_HEAP_LIMIT, false };
    uint8_t *code = lre_compile(length_out, error, error_length, pattern, length, flags, &call);
    if (!code && call.heap_exhausted)
        js__pstrcpy(error, error_length, "Regular expression heap limit exceeded");
    return code;
}
void prts_re_free(void *ptr) {
    if (ptr) free((RegexAllocation *)ptr - 1);
}
int prts_re_exec(const uint8_t *bytecode, const uint16_t *text, int length,
                 int start, int *match_start, int *match_end,
                 int (*cancel)(void *), void *cancel_opaque) {
    /* max 255 captures (2 slots each) + max 255 quantifier/advance registers */
    uint8_t *captures[2 * 255 + 255] = {0};
    int alloc_count = lre_get_alloc_count(bytecode);
    if (alloc_count < 2 || alloc_count > (int)(sizeof(captures) / sizeof(captures[0]))) {
        return LRE_RET_BYTECODE_ERROR;
    }
    RegexCall call = { stack_position(), cancel, cancel_opaque, 0, REGEX_HEAP_LIMIT, false };
    int result = lre_exec(captures, bytecode, (const uint8_t *)text,
                          start, length, 1, &call);
    if (result == 1) {
        *match_start = (int)((captures[0] - (const uint8_t *)text) / 2);
        *match_end = (int)((captures[1] - (const uint8_t *)text) / 2);
    }
    return call.heap_exhausted ? PRTS_RE_HEAP_LIMIT : result;
}

/* A mandatory prefix is proven from the compiler's linear bytecode, never
   guessed from pattern spelling. Stop before any branch/assertion/quantifier.
   Only this pinned upstream bytecode format is accepted here. */
int prts_re_prefix(const uint8_t *bc, int length, uint32_t *prefix, int capacity,
                   int *insensitive, int *complete) {
    int p = 8, n = 0, mode = -1;
    *complete = 0;
    if (length < 21 || bc[p] != OP_split_goto_first || get_u32(bc+p+1) != 6 ||
        bc[p+5] != OP_any || bc[p+6] != OP_goto ||
        (int32_t)get_u32(bc+p+7) != -11) return 0;
    p += 11;
    if (bc[p] != OP_save_start || bc[p+1] != 0) return 0;
    p += 2;
    while (p < length) {
        int op = bc[p];
        if (op == OP_save_start || op == OP_save_end) {
            if (p+2 > length) break;
            p += 2;
            continue;
        }
        if (op == OP_match) { *complete = 1; break; }
        int is_i = op == OP_char_i || op == OP_char32_i;
        int size = op == OP_char || op == OP_char_i ? 3 :
                   op == OP_char32 || op == OP_char32_i ? 5 : 0;
        if (!size || p+size > length || n == capacity ||
            (mode != -1 && mode != is_i)) break;
        mode = is_i;
        prefix[n++] = size == 3 ? get_u16(bc+p+1) : get_u32(bc+p+1);
        p += size;
    }
    *insensitive = mode == 1;
    return n;
}
int prts_re_fold(uint32_t codepoint) { return lre_canonicalize(codepoint, true); }
