/* ekkisuwm built-in compositor (C side).
 *
 * The Rust window manager owns policy and animation; this module owns the GPU.
 * Every frame Rust hands over one list of items (visual rectangles and looks,
 * keyed by X window id). The compositor draws all redirected top-level windows
 * in X stacking order: a window with an item is drawn with that item's
 * geometry and decoration, any other viewable window (menus, tooltips, the bar)
 * is drawn as-is at its real geometry.
 */
#ifndef EKKISUWM_COMPOSITOR_H
#define EKKISUWM_COMPOSITOR_H

#include <stdint.h>

typedef struct {
    uint32_t xid;
    float x, y, w, h;            /* visual rectangle, root coordinates */
    float alpha;                 /* 0..1 */
    float radius;                /* corner radius in px */
    float border;                /* border width in px, drawn outside the rect */
    uint32_t border_a, border_b; /* ARGB gradient ends */
    float border_angle;          /* degrees */
    float shadow_range;          /* 0 = no shadow */
    float shadow_power;
    uint32_t shadow_color;       /* ARGB */
    float shadow_dx, shadow_dy;
    float dim;                   /* 0..1 darken */
    int32_t blur;                /* 0 none; 1 live blur of what is behind; 2 blurred
                                    background only (cached; Hyprland new_optimizations) */
    int32_t hidden;              /* do not draw at all */
    int32_t opaque;              /* ignore the window's alpha channel */
    float clip_x, clip_y, clip_w, clip_h; /* scissor; clip_w <= 0: none */
} ekc_item;

typedef struct {
    int32_t passes;      /* dual-kawase levels, 0 disables blur */
    float size;          /* sample offset */
    float noise;
    float brightness;
    float contrast;
    float vibrancy;
} ekc_blur;

/* 0 on success; on failure `err` holds a reason and the WM runs uncomposited. */
int ekc_init(char *err, int errlen);
void ekc_shutdown(void);
/* File descriptor of the compositor's own X connection, for poll(2). */
int ekc_fd(void);
/* Handle pending events; returns 1 when something changed on screen. */
int ekc_dispatch(void);
/* 1 once the window has produced content that can be drawn. */
int ekc_window_ready(uint32_t xid);
/* 1 if the window uses a 32-bit (ARGB) visual. */
int ekc_window_argb(uint32_t xid);
void ekc_set_background(uint32_t top, uint32_t bottom);
void ekc_set_blur(const ekc_blur *blur);
/* Draw and present one frame. Returns render time in microseconds. */
int64_t ekc_frame(const ekc_item *items, int count);
/* Stop compositing (fullscreen games present directly) or resume. */
void ekc_suspend(int on);
int ekc_suspended(void);
/* Vsync availability: 1 if a swap-interval extension was enabled. */
int ekc_vsync(void);
/* Repaint the whole screen on the next frame (Hyprland: forcerendererreload). */
void ekc_damage_all(void);
/* Frames that reached the GPU and the mean fraction of the screen redrawn. */
void ekc_stats(long *frames, double *mean_area);

#endif
