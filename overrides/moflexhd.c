/* moflexhd: higher-resolution MOFLEX movies (issue #7).
 *
 * The movie player (mw::mo, Mobiclip) runs as the game's own code. Before a
 * decoded picture goes to the YUV-to-RGB converter, it is put through a
 * deblocking filter (mwmofilterDeblockerApply -> MoDeblock), hand-written
 * ARMv6 SIMD that is by far the most expensive part of playing a movie here:
 * about 43% of the CPU of the game's own 400x240 movies, and 58% of a
 * 1024x576 one's (dev/reports/moflexhd.md). The player itself already treats
 * it as optional: it only deblocks while the decoder is three or more
 * pictures ahead, and shows pictures undeblocked whenever it falls behind.
 *
 * A picture larger than the console's 400x240 (a modder's HD movie) was shown
 * undeblocked here, always (1.4.1): MoDeblock answers "nothing filtered"
 * (0), which mwmofilterDeblockerApply turns into the undeblocked picture,
 * the same thing the player does when it is behind. The game's own movies
 * (all 400x240, and every one smaller) go through the game's filter as
 * before, byte for byte.
 *
 * issues #7 (a modder's HD footage looked blockier in Haiku than the same
 * MOFLEX decoded by MoflexTool, which deblocks): an HD picture is deblocked
 * again where the PC affords it. The filter's time on HD pictures is kept
 * (a running average of its wall time, QueryPerformanceCounter); while it
 * stays under HD_DEBLOCK_MAX_US (1024x576 takes about 15 ms on an
 * i9-13900KS, of the 33 ms a picture has at 30 a second) HD pictures are
 * deblocked, and the player's own rule still skips the filter whenever the
 * decoder falls behind. Over it (a slower PC) they are shown undeblocked
 * as in 1.4.1, with one picture in HD_DEBLOCK_RETRY deblocked to measure
 * again. FATES_MOVIE_DEBLOCK_HD=0 keeps 1.4.1's rule (tests).
 *
 * FATES_MOVIE_STATS=1 (tests) also times the decoder and the filter, by the
 * CPU time of the thread running them (zakuro-core moflexhd.rs).
 */
#include <stdint.h>
#include <stdlib.h>
#include "overrides.h"

/* zakuro-core moflexhd.rs */
extern volatile uint32_t moflexhd_counting;
extern void moflexhd_note(uint32_t kind, uint64_t cycles, uint32_t pixels);
enum { MOFLEXHD_DECODE, MOFLEXHD_DEBLOCK, MOFLEXHD_UNDEBLOCKED };

#ifdef _WIN32
__declspec(dllimport) void *__stdcall GetCurrentThread(void);
__declspec(dllimport) int __stdcall QueryThreadCycleTime(void *thread, uint64_t *cycles);

static uint64_t moflexhd_cycles(void) {
    uint64_t cycles = 0;
    QueryThreadCycleTime(GetCurrentThread(), &cycles);
    return cycles;
}
#else
/* Linux: Haiku's own build. Thread CPU time in nanoseconds, which
 * moflexhd_note takes as well as cycles ("cycles or nanoseconds"). */
#include <time.h>

static uint64_t moflexhd_cycles(void) {
    struct timespec ts;
    clock_gettime(CLOCK_THREAD_CPUTIME_ID, &ts);
    return (uint64_t)ts.tv_sec * 1000000000u + (uint64_t)ts.tv_nsec;
}
#endif

/* words: the thread's cycles at the call, low and high, and the pixels */
static void moflexhd_timed(Context *ctx, const uint32_t *words, uint32_t kind) {
    (void)ctx;
    uint64_t start = words[0] | (uint64_t)words[1] << 32;
    moflexhd_note(kind, moflexhd_cycles() - start, words[2]);
}
static void moflexhd_decoded(Context *ctx, const uint32_t *words) { moflexhd_timed(ctx, words, MOFLEXHD_DECODE); }
static void moflexhd_deblocked(Context *ctx, const uint32_t *words) { moflexhd_timed(ctx, words, MOFLEXHD_DEBLOCK); }

/* issues #7: the HD filter's wall time */
#ifdef _WIN32
__declspec(dllimport) int __stdcall QueryPerformanceCounter(int64_t *count);
__declspec(dllimport) int __stdcall QueryPerformanceFrequency(int64_t *frequency);
static int64_t hd_now(void) {
    int64_t count = 0;
    QueryPerformanceCounter(&count);
    return count;
}
static int64_t hd_frequency(void) {
    int64_t frequency = 0;
    QueryPerformanceFrequency(&frequency);
    return frequency;
}
#else
/* Linux: Haiku's own build. CLOCK_MONOTONIC wall time in nanoseconds, with a
 * frequency of 1e9, so the microsecond math in moflexhd_hd_deblocked is
 * unchanged. */
#include <time.h>
static int64_t hd_now(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (int64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}
static int64_t hd_frequency(void) { return 1000000000; }
#endif
#define HD_DEBLOCK_MAX_US 18000u
#define HD_DEBLOCK_RETRY 64u
static uint32_t hd_deblock_us;   /* the running average, microseconds (0: none yet) */
static uint32_t hd_undeblocked;  /* HD pictures shown undeblocked since the last measured */
static int hd_deblock_rule = -1; /* 1 deblock HD where affordable, 0 never (FATES_MOVIE_DEBLOCK_HD=0) */
/* words: cycles at the call low, high, pixels, QPC at the call low, high */
static void moflexhd_hd_deblocked(Context *ctx, const uint32_t *words) {
    static int64_t frequency;
    if (!frequency) frequency = hd_frequency();
    int64_t start = (int64_t)(words[3] | (uint64_t)words[4] << 32);
    uint64_t us = frequency > 0 ? (uint64_t)(hd_now() - start) * 1000000u / (uint64_t)frequency : 0;
    if (us > 1000000u) us = 1000000u;
    hd_deblock_us = hd_deblock_us ? (uint32_t)((hd_deblock_us * 3u + us) / 4u) : (uint32_t)us;
    if (moflexhd_counting) moflexhd_timed(ctx, words, MOFLEXHD_DEBLOCK);
}

/* MoDeblock(const MoDeblocking&): r0 points at the picture's description,
   width at +0x18 and height at +0x1C (as mwmofilterDeblockerApply fills it) */
RECOMP_OVERRIDE(0x00169118) {
    uint32_t width = mem_read32(ctx, ctx->r[0] + 0x18), height = mem_read32(ctx, ctx->r[0] + 0x1C);
    if ((uint64_t)width * height > 400u * 240u) {
        if (hd_deblock_rule < 0) {
            const char *rule = getenv("FATES_MOVIE_DEBLOCK_HD");
            hd_deblock_rule = !(rule && rule[0] == '0');
        }
        /* issues #7: deblocked while affordable, one in HD_DEBLOCK_RETRY
           measured again when not */
        if (hd_deblock_rule && (hd_deblock_us <= HD_DEBLOCK_MAX_US || ++hd_undeblocked >= HD_DEBLOCK_RETRY)) {
            hd_undeblocked = 0;
            uint64_t cycles = moflexhd_counting ? moflexhd_cycles() : 0;
            int64_t now = hd_now();
            CALL_THEN(RECOMP_ORIGINAL(0x00169118), moflexhd_hd_deblocked, (uint32_t)cycles, (uint32_t)(cycles >> 32), width * height,
                      (uint32_t)(uint64_t)now, (uint32_t)((uint64_t)now >> 32));
            return;
        }
        if (moflexhd_counting) moflexhd_note(MOFLEXHD_UNDEBLOCKED, 0, width * height);
        ctx->r[0] = 0;
        RETURN_TO(ctx->r[14]);
    }
    if (moflexhd_counting) {
        uint64_t now = moflexhd_cycles();
        CALL_THEN(RECOMP_ORIGINAL(0x00169118), moflexhd_deblocked, (uint32_t)now, (uint32_t)(now >> 32), width * height);
        return;
    }
    CALL(RECOMP_ORIGINAL(0x00169118));
}

/* VX2DecoderUnpack(VX2DecoderData&, const void*, unsigned int): one picture
   decoded; the decoder's size is in its state, r0's first word: width at +4,
   height at +8 (VX2DecoderInit).
   moflexdec: the decoder is hand-written ARM that jumps through tables and
   returns through registers, so its recompiled code often hands control
   back up the host's stack before the picture is done (no exit asked, r15
   still inside the decoder), and the guest goes on from r15 through the
   dispatcher. CALL_THEN takes "no exit" for "returned" and ran the tail
   right away, so the decode counted ~0.01 ms a picture (moflexhd.md's
   numbers for the decode were that early part only). The tail now waits
   for the guest to come back to the return address, as it does after an
   exit. Timing only (FATES_MOVIE_STATS); off, a plain call as before. */
static void moflexhd_then(Context *ctx, uint32_t ret, uint32_t sp, RecompTail tail, const uint32_t *words) {
    if (!ctx->exit && (ctx->r[15] | ctx->thumb) == ret && ctx->r[13] == sp) tail(ctx, words);
    else recomp_tail_defer(ctx, ret, sp, tail, "moflexhd_decoded", words);
}

RECOMP_OVERRIDE(0x001666E0) {
    if (moflexhd_counting) {
        uint32_t state = mem_read32(ctx, ctx->r[0]);
        uint32_t pixels = state ? mem_read32(ctx, state + 4) * mem_read32(ctx, state + 8) : 0;
        uint64_t now = moflexhd_cycles();
        const uint32_t ret = ctx->r[14], sp = ctx->r[13];
        const uint32_t words[RECOMP_TAIL_WORDS] = {(uint32_t)now, (uint32_t)(now >> 32), pixels};
        if (UNLIKELY(++ctx->depth > RECOMP_DEPTH_LIMIT)) { ctx->depth--; ctx->exit = EXIT_UNWIND; return; }
        RECOMP_ORIGINAL(0x001666E0)(ctx);
        ctx->depth--;
        moflexhd_then(ctx, ret, sp, moflexhd_decoded, words);
        return;
    }
    CALL(RECOMP_ORIGINAL(0x001666E0));
}

/* zakuro-core moflexhd.rs: says once that a movie this large can't play */
extern void moflexhd_unplayable(uint32_t width, uint32_t height);

/* mw::mo::helper::Player::DecodeVideoData(void), each turn of the player
   thread. The game's decoder (VX2DecoderInit) takes pictures up to 1024
   wide, and its textures are at most 1024x1024 (the 3DS's limit), so a
   larger movie never shows a picture: on the console and here before, the
   player waited for one forever, a black screen the game never left (and
   one over 1024 high would have its pictures written past its textures).
   Such a movie is now skipped as Start skips one: the movie thread
   (is::app::movie::MovieThread, whose player is at +0x140) is marked as
   having shown a picture (+0x6EF), which MovieLeave wants before it looks
   at the buttons, with none newer to wait for (+0xB8 -1, as before the
   first), and overrides/qol.c's MovieLeave gives it the Start
   press (moflexhd_skip); it marks the movie skipped, blacks out and stops
   the sound. Once it skips (+0x6F0), the player stops (state 7, which
   StartPlayback and the movie thread's loop leave on) and the movie ends
   the way a skipped one does. Nothing is decoded meanwhile. */
uint32_t moflexhd_skip;

RECOMP_OVERRIDE(0x002269F8) {
    uint32_t player = ctx->r[0];
    for (uint32_t screen = 0; screen < 2; screen++) {
        int32_t stream = (int32_t)mem_read32(ctx, player + 0x48C + screen * 4);
        if (stream < 0 || stream > 7) continue;
        uint32_t decoder = mem_read32(ctx, player + 0x30C + (uint32_t)stream * 4);
        uint32_t info = player + 0x32C + (uint32_t)stream * 0x28;
        uint32_t width = mem_read32(ctx, info + 0x14), height = mem_read32(ctx, info + 0x18);
        int unplayable = width > 1024 || height > 1024 || (decoder && !mem_read32(ctx, decoder + 4));
        if (unplayable) {
            uint32_t thread = player - 0x140;
            moflexhd_unplayable(width, height);
            if (mem_read8(ctx, thread + 0x6F0)) {
                mem_write32(ctx, player + 0xC, 7);
                moflexhd_skip = 0;
            } else {
                mem_write8(ctx, thread + 0x6EF, 1);
                mem_write32(ctx, thread + 0xB8, 0xFFFFFFFFu); /* no picture to wait for */
                moflexhd_skip = 1;
            }
            RETURN_TO(ctx->r[14]);
        }
    }
    CALL(RECOMP_ORIGINAL(0x002269F8));
}

/* mw::mo::mobiclip::Decoder::GetNbPushedFrame(int&): a decoder whose
   VX2DecoderInit failed (a movie over 1024 wide) has no state and leaves the
   count unwritten, and the player's callers (FlushPendingFrames,
   VideoImageRequestStart) then use whatever the stack held as a number of
   pictures. Such a decoder now has none (a safeguard; the skip above keeps
   the player from it). */
RECOMP_OVERRIDE(0x005C506C) {
    if (!mem_read32(ctx, ctx->r[0] + 4)) {
        mem_write32(ctx, ctx->r[1], 0);
        ctx->r[0] = 0;
        RETURN_TO(ctx->r[14]);
    }
    CALL(RECOMP_ORIGINAL(0x005C506C));
}
