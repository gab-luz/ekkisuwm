/* ekkisuwm built-in compositor: Composite + Damage + GLX texture-from-pixmap.
 *
 * Rendering model
 *   - every top-level window is redirected (manual), its pixmap is bound as a
 *     GL texture and refreshed when the Damage extension reports new content;
 *   - a frame redraws the whole screen into an offscreen scene FBO: background,
 *     then windows bottom-to-top (shadow, blur-behind, window, border), then
 *     the scene is blitted to the overlay window and swapped with vsync;
 *   - unmapped and destroyed windows keep their last texture for a short grace
 *     period ("zombies") so the WM can animate them closing.
 *
 * Games: ekc_suspend(1) unredirects everything and releases the overlay, so a
 * fullscreen game (GL, Vulkan, Proton/DXVK) presents straight to the screen.
 */
#define _GNU_SOURCE
#include "compositor.h"

#include <epoxy/gl.h>
#include <epoxy/glx.h>

#include <X11/Xlib.h>
#include <X11/Xatom.h>
#include <X11/Xutil.h>
#include <X11/extensions/Xcomposite.h>
#include <X11/extensions/Xdamage.h>
#include <X11/extensions/Xfixes.h>
#include <X11/extensions/shape.h>

#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define MAX_LEVELS 6
#define ZOMBIE_GRACE 0.35

/* Screen-space rectangle, top-left origin; empty when x1 <= x0 or y1 <= y0. */
typedef struct {
    float x0, y0, x1, y1;
} Box;

static Box box_empty(void) { return (Box){1e9f, 1e9f, -1e9f, -1e9f}; }
static int box_is_empty(Box b) { return b.x1 <= b.x0 || b.y1 <= b.y0; }
static Box box_rect(float x, float y, float w, float h) { return (Box){x, y, x + w, y + h}; }
static Box box_union(Box a, Box b) {
    if (box_is_empty(a)) return b;
    if (box_is_empty(b)) return a;
    return (Box){fminf(a.x0, b.x0), fminf(a.y0, b.y0), fmaxf(a.x1, b.x1), fmaxf(a.y1, b.y1)};
}
static Box box_meet(Box a, Box b) {
    return (Box){fmaxf(a.x0, b.x0), fmaxf(a.y0, b.y0), fminf(a.x1, b.x1), fminf(a.y1, b.y1)};
}
static int box_hit(Box a, Box b) { return !box_is_empty(box_meet(a, b)); }
static int box_contains(Box outer, Box in) {
    return in.x0 >= outer.x0 && in.y0 >= outer.y0 && in.x1 <= outer.x1 && in.y1 <= outer.y1;
}
static int box_eq(Box a, Box b) { return a.x0 == b.x0 && a.y0 == b.y0 && a.x1 == b.x1 && a.y1 == b.y1; }

typedef struct Win {
    Window id;
    int x, y, w, h, bw;
    int depth;
    VisualID visual;
    int input_only;
    int mapped;
    int destroyed;
    int zombie;
    double zombie_since;
    Damage damage;
    Pixmap pixmap;
    GLXPixmap glx;
    GLuint tex;
    int tex_w, tex_h;
    int y_inverted;
    int argb;
    int need_rename;
    int need_rebind;
    int ready;
    int referenced;
    /* What the last frame drew, for damage tracking. */
    int last_drawn;
    int had_item;
    Box last_box;
    ekc_item last_item;
    /* New client pixels, a restack or a rebind since the last frame. */
    int content_dmg;
} Win;

typedef struct {
    VisualID visual;
    int depth;
    GLXFBConfig cfg;
    int ok;
    int y_inverted;
    int rgba;
} FbCache;

static struct {
    Display *dpy;
    int screen;
    Window root;
    int sw, sh;
    int damage_event, damage_error;
    Window overlay;
    Window glwin;
    Visual *glvisual;
    int gldepth;
    Colormap glcmap;
    int targets_stale;
    GLuint bg_fbo, bg_tex;
    int bg_dirty;
    int debug;
    Window cm_owner;
    GLXWindow glxwin;
    GLXContext ctx;
    GLXFBConfig wincfg;
    int vsync;
    int suspended;
    int ok;

    Win **wins;
    int nwins, capwins;

    FbCache fb[16];
    int nfb;

    GLuint vao, vbo;
    GLuint prog_main, prog_down, prog_up, prog_blit;
    GLuint scene_fbo, scene_tex;
    GLuint lvl_fbo[MAX_LEVELS + 1], lvl_tex[MAX_LEVELS + 1];
    int lvl_w[MAX_LEVELS + 1], lvl_h[MAX_LEVELS + 1];

    uint32_t bg_top, bg_bottom;
    ekc_blur blur;

    /* wallpaper from _XROOTPMAP_ID */
    Atom a_rootpmap, a_esetroot, a_cm;
    Pixmap wall_pixmap;
    GLXPixmap wall_glx;
    GLuint wall_tex;
    int wall_w, wall_h, wall_yinv;
    int dirty;
    /* Damage: `full` repaints everything; `acc` collects boxes from events
     * (removed windows) between frames; `dmg` is this frame's scissor. */
    int full;
    Box acc;
    Box dmg;
    int no_partial;
    long frames_drawn;
    double area_drawn;
} C;

/* ------------------------------------------------------------------ util */

static double now_s(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec + ts.tv_nsec / 1e9;
}

static int ignore_errors(Display *d, XErrorEvent *e) {
    (void)d;
    (void)e;
    /* Windows vanish between events and requests all the time; the frame
     * loop tolerates every resulting BadWindow/BadDrawable/BadDamage. */
    return 0;
}

static void color4(uint32_t argb, float out[4]) {
    float a = ((argb >> 24) & 0xff) / 255.0f;
    out[0] = ((argb >> 16) & 0xff) / 255.0f * a; /* premultiplied */
    out[1] = ((argb >> 8) & 0xff) / 255.0f * a;
    out[2] = (argb & 0xff) / 255.0f * a;
    out[3] = a;
}

/* --------------------------------------------------------------- shaders */

static const char *VS_MAIN =
    "#version 330 core\n"
    "layout(location=0) in vec2 a_pos;\n"
    "uniform vec4 u_rect; uniform vec2 u_screen;\n"
    "out vec2 v_local; out vec2 v_screen;\n"
    "void main(){ vec2 p = u_rect.xy + a_pos*u_rect.zw; v_local = a_pos*u_rect.zw; v_screen = p;\n"
    "  gl_Position = vec4(p.x/u_screen.x*2.0-1.0, 1.0-p.y/u_screen.y*2.0, 0.0, 1.0); }\n";

/* mode 0 window, 1 border, 2 shadow, 3 blurred backdrop, 4 background */
static const char *FS_MAIN =
    "#version 330 core\n"
    "in vec2 v_local; in vec2 v_screen; out vec4 o;\n"
    "uniform int u_mode; uniform vec2 u_screen; uniform vec4 u_rect;\n"
    "uniform vec4 u_win;      /* window rect inside u_rect: x,y,w,h (local px) */\n"
    "uniform float u_radius, u_alpha, u_dim, u_border, u_range, u_power, u_angle;\n"
    "uniform vec4 u_c1, u_c2; uniform int u_opaque, u_yinv, u_hasbg;\n"
    "uniform sampler2D u_tex;\n"
    "uniform float u_noise, u_bright, u_contrast, u_vibrancy;\n"
    "float sdr(vec2 p, vec2 b, float r){ r=min(r,min(b.x,b.y)); vec2 q=abs(p)-b+r; return length(max(q,0.0))+min(max(q.x,q.y),0.0)-r; }\n"
    "float hash(vec2 p){ return fract(sin(dot(p,vec2(12.9898,78.233)))*43758.5453); }\n"
    "void main(){\n"
    "  vec2 c = u_win.xy + u_win.zw*0.5; vec2 p = v_local - c; vec2 hb = u_win.zw*0.5;\n"
    "  float d = sdr(p, hb, u_radius);\n"
    "  if(u_mode==0){\n"
    "    vec2 uv = (v_local-u_win.xy)/u_win.zw; if(u_yinv==0) uv.y = 1.0-uv.y;\n"
    "    vec4 t = texture(u_tex, uv); if(u_opaque==1) t.a = 1.0;\n"
    "    float cov = clamp(0.5-d, 0.0, 1.0);\n"
    "    t.rgb *= (1.0-u_dim);\n"
    "    o = t*cov*u_alpha;\n"
    "  } else if(u_mode==1){\n"
    "    float dout = sdr(p, hb+u_border, u_radius>0.0 ? u_radius+u_border : 0.0);\n"
    "    float cov = clamp(0.5-dout,0.0,1.0)*clamp(0.5+d,0.0,1.0);\n"
    "    float a = radians(u_angle); vec2 dir = vec2(cos(a), -sin(a));\n"
    "    float ext = abs(dir.x)*hb.x+abs(dir.y)*hb.y+u_border;\n"
    "    float t = clamp(dot(p,dir)/(2.0*ext)+0.5, 0.0, 1.0);\n"
    "    o = mix(u_c1,u_c2,t)*cov*u_alpha;\n"
    "  } else if(u_mode==2){\n"
    "    float s = d>0.0 ? pow(clamp(1.0-d/u_range,0.0,1.0), u_power) : 1.0;\n"
    "    float inside = clamp(0.5-d,0.0,1.0);\n"
    "    o = u_c1*s*(1.0-inside*u_opaque)*u_alpha;\n"
    "  } else if(u_mode==3){\n"
    "    vec2 uv = vec2(v_screen.x/u_screen.x, 1.0-v_screen.y/u_screen.y);\n"
    "    vec3 col = texture(u_tex, uv).rgb;\n"
    "    float l = dot(col, vec3(0.2126,0.7152,0.0722));\n"
    "    col = mix(vec3(l), col, 1.0+u_vibrancy);\n"
    "    col = (col-0.5)*u_contrast+0.5; col *= u_bright;\n"
    "    col += (hash(v_screen)-0.5)*u_noise;\n"
    "    float cov = clamp(0.5-d, 0.0, 1.0);\n"
    "    o = vec4(clamp(col,0.0,1.0),1.0)*cov*u_alpha;\n"
    "  } else {\n"
    "    if(u_hasbg==1){ vec2 uv=v_local/u_rect.zw; if(u_yinv==0) uv.y=1.0-uv.y; o=vec4(texture(u_tex,uv).rgb,1.0); }\n"
    "    else { float t = v_local.y/u_rect.w; o = mix(u_c1,u_c2,t); }\n"
    "  }\n"
    "}\n";

static const char *VS_PASS =
    "#version 330 core\n"
    "layout(location=0) in vec2 a_pos; out vec2 v_uv;\n"
    "void main(){ v_uv = a_pos; gl_Position = vec4(a_pos*2.0-1.0, 0.0, 1.0); }\n";

static const char *FS_DOWN =
    "#version 330 core\n"
    "in vec2 v_uv; out vec4 o; uniform sampler2D u_tex; uniform vec2 u_half; uniform float u_off;\n"
    "void main(){ vec2 h = u_half*u_off;\n"
    "  vec4 s = texture(u_tex,v_uv)*4.0;\n"
    "  s += texture(u_tex,v_uv-h); s += texture(u_tex,v_uv+h);\n"
    "  s += texture(u_tex,v_uv+vec2(h.x,-h.y)); s += texture(u_tex,v_uv-vec2(h.x,-h.y));\n"
    "  o = s/8.0; }\n";

static const char *FS_UP =
    "#version 330 core\n"
    "in vec2 v_uv; out vec4 o; uniform sampler2D u_tex; uniform vec2 u_half; uniform float u_off;\n"
    "void main(){ vec2 h = u_half*u_off; vec4 s = vec4(0.0);\n"
    "  s += texture(u_tex,v_uv+vec2(-h.x*2.0,0.0)); s += texture(u_tex,v_uv+vec2(-h.x,h.y))*2.0;\n"
    "  s += texture(u_tex,v_uv+vec2(0.0,h.y*2.0)); s += texture(u_tex,v_uv+vec2(h.x,h.y))*2.0;\n"
    "  s += texture(u_tex,v_uv+vec2(h.x*2.0,0.0)); s += texture(u_tex,v_uv+vec2(h.x,-h.y))*2.0;\n"
    "  s += texture(u_tex,v_uv+vec2(0.0,-h.y*2.0)); s += texture(u_tex,v_uv+vec2(-h.x,-h.y))*2.0;\n"
    "  o = s/12.0; }\n";

static const char *FS_BLIT =
    "#version 330 core\n"
    "in vec2 v_uv; out vec4 o; uniform sampler2D u_tex;\n"
    "void main(){ o = vec4(texture(u_tex, v_uv).rgb, 1.0); }\n";

static GLuint compile(GLenum type, const char *src, char *err, int errlen) {
    GLuint s = glCreateShader(type);
    glShaderSource(s, 1, &src, NULL);
    glCompileShader(s);
    GLint ok = 0;
    glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
    if (!ok) {
        char log[1024];
        glGetShaderInfoLog(s, sizeof log, NULL, log);
        snprintf(err, errlen, "shader: %s", log);
        return 0;
    }
    return s;
}

static GLuint program(const char *vs, const char *fs, char *err, int errlen) {
    GLuint v = compile(GL_VERTEX_SHADER, vs, err, errlen);
    GLuint f = v ? compile(GL_FRAGMENT_SHADER, fs, err, errlen) : 0;
    if (!v || !f) return 0;
    GLuint p = glCreateProgram();
    glAttachShader(p, v);
    glAttachShader(p, f);
    glLinkProgram(p);
    GLint ok = 0;
    glGetProgramiv(p, GL_LINK_STATUS, &ok);
    glDeleteShader(v);
    glDeleteShader(f);
    if (!ok) {
        snprintf(err, errlen, "program link failed");
        return 0;
    }
    return p;
}

#define U(p, n) glGetUniformLocation(p, n)

/* ------------------------------------------------------------ fbconfigs */

static FbCache *fb_for(VisualID visual, int depth) {
    for (int i = 0; i < C.nfb; i++)
        if (C.fb[i].visual == visual) return &C.fb[i];
    if (C.nfb >= 16) return NULL;
    FbCache *f = &C.fb[C.nfb++];
    memset(f, 0, sizeof *f);
    f->visual = visual;
    f->depth = depth;
    int n = 0;
    GLXFBConfig *cfgs = glXGetFBConfigs(C.dpy, C.screen, &n);
    int best = -1, best_exact = 0;
    for (int i = 0; i < n; i++) {
        int drawable = 0, rgb = 0, rgba = 0, targets = 0, dbl = 0, vid = 0;
        glXGetFBConfigAttrib(C.dpy, cfgs[i], GLX_DRAWABLE_TYPE, &drawable);
        if (!(drawable & GLX_PIXMAP_BIT)) continue;
        glXGetFBConfigAttrib(C.dpy, cfgs[i], GLX_BIND_TO_TEXTURE_RGB_EXT, &rgb);
        glXGetFBConfigAttrib(C.dpy, cfgs[i], GLX_BIND_TO_TEXTURE_RGBA_EXT, &rgba);
        glXGetFBConfigAttrib(C.dpy, cfgs[i], GLX_BIND_TO_TEXTURE_TARGETS_EXT, &targets);
        if (!(targets & GLX_TEXTURE_2D_BIT_EXT)) continue;
        if (depth == 32 ? !rgba : !(rgb || rgba)) continue;
        XVisualInfo *vi = glXGetVisualFromFBConfig(C.dpy, cfgs[i]);
        if (!vi) continue;
        int vdepth = vi->depth;
        vid = vi->visualid;
        XFree(vi);
        if (vdepth != depth) continue;
        glXGetFBConfigAttrib(C.dpy, cfgs[i], GLX_DOUBLEBUFFER, &dbl);
        int exact = (VisualID)vid == visual;
        if (best < 0 || (exact && !best_exact) || (exact == best_exact && !dbl)) {
            best = i;
            best_exact = exact;
            f->rgba = depth == 32 ? 1 : !rgb;
        }
    }
    if (best >= 0) {
        f->cfg = cfgs[best];
        f->ok = 1;
        int yinv = 0;
        glXGetFBConfigAttrib(C.dpy, cfgs[best], GLX_Y_INVERTED_EXT, &yinv);
        f->y_inverted = yinv;
    }
    if (cfgs) XFree(cfgs);
    return f;
}

/* -------------------------------------------------------------- windows */

static Win *find(Window id) {
    for (int i = 0; i < C.nwins; i++)
        if (C.wins[i]->id == id) return C.wins[i];
    return NULL;
}

static Win *find_damage(Damage d) {
    for (int i = 0; i < C.nwins; i++)
        if (C.wins[i]->damage == d) return C.wins[i];
    return NULL;
}

static int index_of(Win *w) {
    for (int i = 0; i < C.nwins; i++)
        if (C.wins[i] == w) return i;
    return -1;
}

static void release_texture(Win *w) {
    if (w->glx) {
        glBindTexture(GL_TEXTURE_2D, w->tex);
        glXReleaseTexImageEXT(C.dpy, w->glx, GLX_FRONT_LEFT_EXT);
        glXDestroyPixmap(C.dpy, w->glx);
        w->glx = 0;
    }
    if (w->pixmap) {
        XFreePixmap(C.dpy, w->pixmap);
        w->pixmap = 0;
    }
    if (w->tex) {
        glDeleteTextures(1, &w->tex);
        w->tex = 0;
    }
}

/* Name a fresh pixmap for the window's current size and bind it. */
static void rename_pixmap(Win *w) {
    if (C.suspended || w->destroyed || !w->mapped || w->input_only) return;
    FbCache *f = fb_for(w->visual, w->depth);
    if (!f || !f->ok) return;
    Pixmap px = XCompositeNameWindowPixmap(C.dpy, w->id);
    if (!px) return;
    int attrs[] = {GLX_TEXTURE_TARGET_EXT, GLX_TEXTURE_2D_EXT,
                   GLX_TEXTURE_FORMAT_EXT, f->rgba ? GLX_TEXTURE_FORMAT_RGBA_EXT : GLX_TEXTURE_FORMAT_RGB_EXT,
                   None};
    GLXPixmap glx = glXCreatePixmap(C.dpy, f->cfg, px, attrs);
    if (!glx) {
        XFreePixmap(C.dpy, px);
        return;
    }
    release_texture(w);
    w->pixmap = px;
    w->glx = glx;
    glGenTextures(1, &w->tex);
    glBindTexture(GL_TEXTURE_2D, w->tex);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
    glXBindTexImageEXT(C.dpy, w->glx, GLX_FRONT_LEFT_EXT, NULL);
    w->tex_w = w->w + 2 * w->bw;
    w->tex_h = w->h + 2 * w->bw;
    w->y_inverted = f->y_inverted;
    w->argb = w->depth == 32;
    w->need_rename = 0;
    w->need_rebind = 0;
    w->content_dmg = 1;
    if (C.debug) fprintf(stderr, "ekc: rename 0x%lx %dx%d+%d+%d tex=%u\n", w->id, w->w, w->h, w->x, w->y, w->tex);
}

static void rebind(Win *w) {
    if (!w->glx) return;
    glBindTexture(GL_TEXTURE_2D, w->tex);
    glXReleaseTexImageEXT(C.dpy, w->glx, GLX_FRONT_LEFT_EXT);
    glXBindTexImageEXT(C.dpy, w->glx, GLX_FRONT_LEFT_EXT, NULL);
    w->need_rebind = 0;
}

static void ensure_damage(Win *w) {
    if (!w->damage && !w->input_only && !w->destroyed)
        w->damage = XDamageCreate(C.dpy, w->id, XDamageReportNonEmpty);
}

static Win *add_window(Window id, int on_top_of_index) {
    XWindowAttributes a;
    if (!XGetWindowAttributes(C.dpy, id, &a)) return NULL;
    if (id == C.overlay || id == C.cm_owner) return NULL;
    Win *w = calloc(1, sizeof *w);
    w->id = id;
    w->x = a.x;
    w->y = a.y;
    w->w = a.width;
    w->h = a.height;
    w->bw = a.border_width;
    w->depth = a.depth;
    w->visual = XVisualIDFromVisual(a.visual);
    w->input_only = a.class == InputOnly;
    w->mapped = a.map_state == IsViewable;
    w->argb = a.depth == 32;
    if (C.nwins == C.capwins) {
        C.capwins = C.capwins ? C.capwins * 2 : 64;
        C.wins = realloc(C.wins, sizeof(Win *) * C.capwins);
    }
    int at = on_top_of_index < 0 ? C.nwins : on_top_of_index + 1;
    if (at > C.nwins) at = C.nwins;
    memmove(&C.wins[at + 1], &C.wins[at], sizeof(Win *) * (C.nwins - at));
    C.wins[at] = w;
    C.nwins++;
    if (!w->input_only) {
        XSelectInput(C.dpy, id, PropertyChangeMask);
        ensure_damage(w);
    }
    if (w->mapped) {
        /* Already mapped (startup, or a resume): the server copied its
         * contents into the new pixmap, so it can be drawn right away. */
        rename_pixmap(w);
        w->ready = w->glx != 0;
    }
    return w;
}

static void remove_window(Win *w) {
    int i = index_of(w);
    if (i < 0) return;
    if (w->last_drawn) C.acc = box_union(C.acc, w->last_box);
    release_texture(w);
    if (w->damage && !w->destroyed) XDamageDestroy(C.dpy, w->damage);
    memmove(&C.wins[i], &C.wins[i + 1], sizeof(Win *) * (C.nwins - i - 1));
    C.nwins--;
    free(w);
}

/* The sibling X named is one we don't track (our selection owner, say):
 * ask the server for the real order and go above the nearest window below
 * `id` that we do track. Without this, the window would drop to the bottom. */
static int position_from_server(Window id) {
    Window r, p, *kids = NULL;
    unsigned int n = 0;
    int at = 0;
    if (!XQueryTree(C.dpy, C.root, &r, &p, &kids, &n)) return 0;
    int me = -1;
    for (unsigned int k = 0; k < n; k++)
        if (kids[k] == id) me = (int)k;
    for (int k = me - 1; k >= 0 && at == 0; k--) {
        Win *below = find(kids[k]);
        if (below) at = index_of(below) + 1;
    }
    if (kids) XFree(kids);
    return at;
}

static void restack(Win *w, Window above) {
    int i = index_of(w);
    if (i < 0) return;
    w->content_dmg = 1; /* stacking changed: its area must be recomposed */
    memmove(&C.wins[i], &C.wins[i + 1], sizeof(Win *) * (C.nwins - i - 1));
    C.nwins--;
    int at = 0;
    if (above != None) {
        at = -1;
        for (int k = 0; k < C.nwins; k++)
            if (C.wins[k]->id == above) {
                at = k + 1;
                break;
            }
        if (at < 0) at = position_from_server(w->id);
    }
    memmove(&C.wins[at + 1], &C.wins[at], sizeof(Win *) * (C.nwins - at));
    C.wins[at] = w;
    C.nwins++;
}

static void scan_tree(void) {
    Window r, p, *kids = NULL;
    unsigned int n = 0;
    if (!XQueryTree(C.dpy, C.root, &r, &p, &kids, &n)) return;
    for (unsigned int i = 0; i < n; i++)
        if (!find(kids[i])) add_window(kids[i], C.nwins - 1);
    if (kids) XFree(kids);
}

/* ------------------------------------------------------------ wallpaper */

static void load_wallpaper(void) {
    C.full = 1;
    C.bg_dirty = 1;
    if (C.wall_glx) {
        glBindTexture(GL_TEXTURE_2D, C.wall_tex);
        glXReleaseTexImageEXT(C.dpy, C.wall_glx, GLX_FRONT_LEFT_EXT);
        glXDestroyPixmap(C.dpy, C.wall_glx);
        C.wall_glx = 0;
    }
    if (C.wall_tex) {
        glDeleteTextures(1, &C.wall_tex);
        C.wall_tex = 0;
    }
    C.wall_pixmap = 0;
    Atom atoms[2] = {C.a_rootpmap, C.a_esetroot};
    for (int k = 0; k < 2 && !C.wall_pixmap; k++) {
        Atom type;
        int format;
        unsigned long n, after;
        unsigned char *data = NULL;
        if (XGetWindowProperty(C.dpy, C.root, atoms[k], 0, 1, False, XA_PIXMAP, &type, &format, &n, &after,
                               &data) == Success &&
            data && n == 1)
            C.wall_pixmap = *(Pixmap *)data;
        if (data) XFree(data);
    }
    if (!C.wall_pixmap) return;
    Window r;
    int x, y;
    unsigned int w, h, bw, depth;
    if (!XGetGeometry(C.dpy, C.wall_pixmap, &r, &x, &y, &w, &h, &bw, &depth)) {
        C.wall_pixmap = 0;
        return;
    }
    XWindowAttributes ra;
    XGetWindowAttributes(C.dpy, C.root, &ra);
    FbCache *f = fb_for(XVisualIDFromVisual(ra.visual), depth);
    if (!f || !f->ok) return;
    int attrs[] = {GLX_TEXTURE_TARGET_EXT, GLX_TEXTURE_2D_EXT, GLX_TEXTURE_FORMAT_EXT,
                   f->rgba ? GLX_TEXTURE_FORMAT_RGBA_EXT : GLX_TEXTURE_FORMAT_RGB_EXT, None};
    C.wall_glx = glXCreatePixmap(C.dpy, f->cfg, C.wall_pixmap, attrs);
    if (!C.wall_glx) return;
    glGenTextures(1, &C.wall_tex);
    glBindTexture(GL_TEXTURE_2D, C.wall_tex);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
    glXBindTexImageEXT(C.dpy, C.wall_glx, GLX_FRONT_LEFT_EXT, NULL);
    C.wall_w = w;
    C.wall_h = h;
    C.wall_yinv = f->y_inverted;
}

/* ---------------------------------------------------------------- FBOs */

static void make_target(GLuint *fbo, GLuint *tex, int w, int h) {
    if (*tex) glDeleteTextures(1, tex);
    if (*fbo) glDeleteFramebuffers(1, fbo);
    glGenTextures(1, tex);
    glBindTexture(GL_TEXTURE_2D, *tex);
    glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA8, w, h, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
    glGenFramebuffers(1, fbo);
    glBindFramebuffer(GL_FRAMEBUFFER, *fbo);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, *tex, 0);
}

static void make_targets(void) {
    C.full = 1;
    make_target(&C.scene_fbo, &C.scene_tex, C.sw, C.sh);
    C.lvl_fbo[0] = C.scene_fbo;
    C.lvl_tex[0] = C.scene_tex;
    C.lvl_w[0] = C.sw;
    C.lvl_h[0] = C.sh;
    for (int i = 1; i <= MAX_LEVELS; i++) {
        C.lvl_w[i] = C.sw >> i > 1 ? C.sw >> i : 1;
        C.lvl_h[i] = C.sh >> i > 1 ? C.sh >> i : 1;
        make_target(&C.lvl_fbo[i], &C.lvl_tex[i], C.lvl_w[i], C.lvl_h[i]);
    }
    make_target(&C.bg_fbo, &C.bg_tex, C.lvl_w[1], C.lvl_h[1]);
    C.bg_dirty = 1;
    glBindFramebuffer(GL_FRAMEBUFFER, 0);
}

/* ------------------------------------------------------------ overlay */

static int grab_overlay(char *err, int errlen) {
    C.overlay = XCompositeGetOverlayWindow(C.dpy, C.root);
    if (!C.overlay) {
        snprintf(err, errlen, "no composite overlay window");
        return -1;
    }
    XserverRegion empty = XFixesCreateRegion(C.dpy, NULL, 0);
    XFixesSetWindowShapeRegion(C.dpy, C.overlay, ShapeInput, 0, 0, empty);
    if (C.glwin) XFixesSetWindowShapeRegion(C.dpy, C.glwin, ShapeInput, 0, 0, empty);
    XFixesDestroyRegion(C.dpy, empty);
    return 0;
}

/* The GL output window lives inside the composite overlay. The server
 * destroys the overlay (and so this child) when it is released, which
 * happens on every suspend, so it is rebuilt on resume. */
static int make_gl_window(char *err, int errlen) {
    XSetWindowAttributes swa = {0};
    swa.colormap = C.glcmap;
    swa.border_pixel = 0;
    swa.background_pixmap = None;
    C.glwin = XCreateWindow(C.dpy, C.overlay, 0, 0, C.sw, C.sh, 0, C.gldepth, InputOutput, C.glvisual,
                            CWColormap | CWBorderPixel | CWBackPixmap, &swa);
    if (!C.glwin) {
        snprintf(err, errlen, "cannot create the GL window");
        return -1;
    }
    XserverRegion empty = XFixesCreateRegion(C.dpy, NULL, 0);
    XFixesSetWindowShapeRegion(C.dpy, C.glwin, ShapeInput, 0, 0, empty);
    XFixesDestroyRegion(C.dpy, empty);
    XMapWindow(C.dpy, C.glwin);
    C.glxwin = glXCreateWindow(C.dpy, C.wincfg, C.glwin, NULL);
    if (C.ctx) glXMakeContextCurrent(C.dpy, C.glxwin, C.glxwin, C.ctx);
    return 0;
}

static void set_swap_interval(void) {
    C.vsync = 0;
    if (epoxy_has_glx_extension(C.dpy, C.screen, "GLX_EXT_swap_control")) {
        glXSwapIntervalEXT(C.dpy, C.glxwin, 1);
        C.vsync = 1;
    } else if (epoxy_has_glx_extension(C.dpy, C.screen, "GLX_MESA_swap_control")) {
        C.vsync = glXSwapIntervalMESA(1) == 0;
    } else if (epoxy_has_glx_extension(C.dpy, C.screen, "GLX_SGI_swap_control")) {
        C.vsync = glXSwapIntervalSGI(1) == 0;
    }
}

static void drop_gl_window(void) {
    glXMakeContextCurrent(C.dpy, None, None, NULL);
    if (C.glxwin) glXDestroyWindow(C.dpy, C.glxwin);
    if (C.glwin) XDestroyWindow(C.dpy, C.glwin);
    C.glxwin = 0;
    C.glwin = 0;
}

/* ---------------------------------------------------------------- init */

int ekc_init(char *err, int errlen) {
    memset(&C, 0, sizeof C);
    C.debug = getenv("EKC_DEBUG") != NULL;
    C.no_partial = getenv("EKC_NO_PARTIAL") != NULL;
    C.full = 1;
    C.acc = box_empty();
    C.bg_top = 0xff1e1e2e;
    C.bg_bottom = 0xff11111b;
    C.blur = (ekc_blur){2, 4.0f, 0.012f, 0.95f, 0.9f, 0.17f};
    C.dpy = XOpenDisplay(NULL);
    if (!C.dpy) {
        snprintf(err, errlen, "cannot open display");
        return -1;
    }
    XSetErrorHandler(ignore_errors);
    C.screen = DefaultScreen(C.dpy);
    C.root = RootWindow(C.dpy, C.screen);
    C.sw = DisplayWidth(C.dpy, C.screen);
    C.sh = DisplayHeight(C.dpy, C.screen);

    int ev, er, major = 0, minor = 2;
    if (!XCompositeQueryExtension(C.dpy, &ev, &er) || !XCompositeQueryVersion(C.dpy, &major, &minor) ||
        (major == 0 && minor < 2)) {
        snprintf(err, errlen, "Composite >= 0.2 missing");
        return -1;
    }
    if (!XDamageQueryExtension(C.dpy, &C.damage_event, &C.damage_error)) {
        snprintf(err, errlen, "Damage extension missing");
        return -1;
    }
    if (!XFixesQueryExtension(C.dpy, &ev, &er)) {
        snprintf(err, errlen, "XFixes extension missing");
        return -1;
    }
    if (!epoxy_has_glx_extension(C.dpy, C.screen, "GLX_EXT_texture_from_pixmap")) {
        snprintf(err, errlen, "GLX_EXT_texture_from_pixmap missing");
        return -1;
    }

    /* One compositing manager per screen: own _NET_WM_CM_Sn or refuse. */
    char name[32];
    snprintf(name, sizeof name, "_NET_WM_CM_S%d", C.screen);
    C.a_cm = XInternAtom(C.dpy, name, False);
    if (XGetSelectionOwner(C.dpy, C.a_cm) != None) {
        snprintf(err, errlen, "another compositor owns %s (picom?)", name);
        return -1;
    }
    C.cm_owner = XCreateSimpleWindow(C.dpy, C.root, -1, -1, 1, 1, 0, 0, 0);
    Xutf8SetWMProperties(C.dpy, C.cm_owner, "ekkisuwm", "ekkisuwm", NULL, 0, NULL, NULL, NULL);
    XSetSelectionOwner(C.dpy, C.a_cm, C.cm_owner, CurrentTime);
    C.a_rootpmap = XInternAtom(C.dpy, "_XROOTPMAP_ID", False);
    C.a_esetroot = XInternAtom(C.dpy, "ESETROOT_PMAP_ID", False);

    /* GL window inside the overlay. */
    int fbattrs[] = {GLX_X_RENDERABLE, True, GLX_DRAWABLE_TYPE, GLX_WINDOW_BIT, GLX_RENDER_TYPE, GLX_RGBA_BIT,
                     GLX_DOUBLEBUFFER, True, GLX_RED_SIZE, 8, GLX_GREEN_SIZE, 8, GLX_BLUE_SIZE, 8, None};
    int n = 0;
    GLXFBConfig *cfgs = glXChooseFBConfig(C.dpy, C.screen, fbattrs, &n);
    XVisualInfo *vi = NULL;
    for (int i = 0; i < n && !vi; i++) {
        XVisualInfo *cand = glXGetVisualFromFBConfig(C.dpy, cfgs[i]);
        if (cand && cand->depth == 24) {
            vi = cand;
            C.wincfg = cfgs[i];
        } else if (cand)
            XFree(cand);
    }
    if (cfgs) XFree(cfgs);
    if (!vi) {
        snprintf(err, errlen, "no 24-bit double-buffered GLX config");
        return -1;
    }
    if (grab_overlay(err, errlen) < 0) return -1;
    C.glvisual = vi->visual;
    C.gldepth = vi->depth;
    C.glcmap = XCreateColormap(C.dpy, C.root, vi->visual, AllocNone);
    XFree(vi);
    if (make_gl_window(err, errlen) < 0) return -1;

    int ctxattrs[] = {GLX_CONTEXT_MAJOR_VERSION_ARB, 3, GLX_CONTEXT_MINOR_VERSION_ARB, 3,
                      GLX_CONTEXT_PROFILE_MASK_ARB, GLX_CONTEXT_CORE_PROFILE_BIT_ARB, None};
    if (epoxy_has_glx_extension(C.dpy, C.screen, "GLX_ARB_create_context"))
        C.ctx = glXCreateContextAttribsARB(C.dpy, C.wincfg, NULL, True, ctxattrs);
    if (!C.ctx) {
        snprintf(err, errlen, "cannot create a GL 3.3 core context");
        return -1;
    }
    glXMakeContextCurrent(C.dpy, C.glxwin, C.glxwin, C.ctx);
    set_swap_interval();

    C.prog_main = program(VS_MAIN, FS_MAIN, err, errlen);
    C.prog_down = C.prog_main ? program(VS_PASS, FS_DOWN, err, errlen) : 0;
    C.prog_up = C.prog_down ? program(VS_PASS, FS_UP, err, errlen) : 0;
    C.prog_blit = C.prog_up ? program(VS_PASS, FS_BLIT, err, errlen) : 0;
    if (!C.prog_blit) return -1;

    static const float quad[] = {0, 0, 1, 0, 0, 1, 1, 1};
    glGenVertexArrays(1, &C.vao);
    glBindVertexArray(C.vao);
    glGenBuffers(1, &C.vbo);
    glBindBuffer(GL_ARRAY_BUFFER, C.vbo);
    glBufferData(GL_ARRAY_BUFFER, sizeof quad, quad, GL_STATIC_DRAW);
    glEnableVertexAttribArray(0);
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, NULL);
    make_targets();

    XGrabServer(C.dpy);
    XCompositeRedirectSubwindows(C.dpy, C.root, CompositeRedirectManual);
    XSelectInput(C.dpy, C.root, SubstructureNotifyMask | StructureNotifyMask | PropertyChangeMask);
    scan_tree();
    XUngrabServer(C.dpy);
    load_wallpaper();
    XFlush(C.dpy);
    C.ok = 1;
    C.dirty = 1;
    return 0;
}

void ekc_shutdown(void) {
    if (!C.dpy) return;
    if (C.ok) {
        while (C.nwins) remove_window(C.wins[C.nwins - 1]);
        if (!C.suspended) XCompositeUnredirectSubwindows(C.dpy, C.root, CompositeRedirectManual);
        drop_gl_window();
        if (C.ctx) glXDestroyContext(C.dpy, C.ctx);
        if (!C.suspended) XCompositeReleaseOverlayWindow(C.dpy, C.root);
        XSetSelectionOwner(C.dpy, C.a_cm, None, CurrentTime);
    }
    XCloseDisplay(C.dpy);
    C.dpy = NULL;
    C.ok = 0;
}

int ekc_fd(void) { return C.dpy ? ConnectionNumber(C.dpy) : -1; }
int ekc_vsync(void) { return C.vsync; }
int ekc_suspended(void) { return C.suspended; }

int ekc_window_ready(uint32_t xid) {
    Win *w = find(xid);
    return w && w->ready && w->tex;
}

int ekc_window_argb(uint32_t xid) {
    Win *w = find(xid);
    return w ? w->argb : 0;
}

void ekc_set_background(uint32_t top, uint32_t bottom) {
    C.bg_top = top;
    C.bg_bottom = bottom;
    C.dirty = 1;
    C.full = 1;
    C.bg_dirty = 1;
}

void ekc_set_blur(const ekc_blur *blur) {
    C.blur = *blur;
    if (C.blur.passes > MAX_LEVELS) C.blur.passes = MAX_LEVELS;
    if (C.blur.passes < 0) C.blur.passes = 0;
    C.dirty = 1;
    C.full = 1;
    C.bg_dirty = 1;
}

void ekc_damage_all(void) { C.full = 1; }

/* Frames that reached the GPU, and the mean share of the screen they redrew. */
void ekc_stats(long *frames, double *mean_area) {
    *frames = C.frames_drawn;
    double screen = (double)C.sw * C.sh;
    *mean_area = C.frames_drawn && screen > 0 ? C.area_drawn / C.frames_drawn / screen : 0;
}

/* ------------------------------------------------------------- events */

int ekc_dispatch(void) {
    if (!C.ok) return 0;
    int changed = 0;
    while (XPending(C.dpy)) {
        XEvent e;
        XNextEvent(C.dpy, &e);
        if (e.type == C.damage_event + XDamageNotify) {
            XDamageNotifyEvent *d = (XDamageNotifyEvent *)&e;
            XDamageSubtract(C.dpy, d->damage, None, None);
            Win *w = find_damage(d->damage);
            if (w && w->mapped && !C.suspended) {
                if (w->need_rename || !w->glx)
                    rename_pixmap(w);
                else
                    w->need_rebind = 1;
                w->content_dmg = 1;
                if (w->glx) w->ready = 1;
                changed = 1;
            }
            continue;
        }
        switch (e.type) {
        case CreateNotify:
            if (e.xcreatewindow.parent == C.root && !find(e.xcreatewindow.window))
                add_window(e.xcreatewindow.window, C.nwins - 1);
            break;
        case DestroyNotify: {
            Win *w = find(e.xdestroywindow.window);
            if (w) {
                w->destroyed = 1;
                w->damage = 0; /* destroyed with the window */
                if (!w->zombie) {
                    w->zombie = 1;
                    w->zombie_since = now_s();
                }
                w->mapped = 0;
                changed = 1;
            }
            break;
        }
        case MapNotify: {
            Win *w = find(e.xmap.window);
            if (w) {
                w->mapped = 1;
                w->zombie = 0;
                w->need_rename = 1;
                /* Keep drawing the previous texture (if any) until the client
                 * paints; a brand new window waits for its first damage. */
                if (!w->tex) w->ready = 0;
                ensure_damage(w);
                changed = 1;
            }
            break;
        }
        case UnmapNotify: {
            Win *w = find(e.xunmap.window);
            if (w && w->mapped) {
                w->mapped = 0;
                w->zombie = 1;
                w->zombie_since = now_s();
                changed = 1;
            }
            break;
        }
        case ReparentNotify: {
            Win *w = find(e.xreparent.window);
            if (e.xreparent.parent == C.root) {
                if (!w) add_window(e.xreparent.window, C.nwins - 1);
            } else if (w) {
                remove_window(w);
            }
            changed = 1;
            break;
        }
        case ConfigureNotify: {
            if (e.xconfigure.window == C.root) {
                if (e.xconfigure.width != C.sw || e.xconfigure.height != C.sh) {
                    C.sw = e.xconfigure.width;
                    C.sh = e.xconfigure.height;
                    if (C.suspended) {
                        C.targets_stale = 1; /* rebuilt on resume */
                    } else {
                        XResizeWindow(C.dpy, C.glwin, C.sw, C.sh);
                        make_targets();
                        load_wallpaper();
                    }
                    changed = 1;
                }
                break;
            }
            Win *w = find(e.xconfigure.window);
            if (!w) break;
            if (w->w != e.xconfigure.width || w->h != e.xconfigure.height || w->bw != e.xconfigure.border_width)
                w->need_rename = 1;
            w->x = e.xconfigure.x;
            w->y = e.xconfigure.y;
            w->w = e.xconfigure.width;
            w->h = e.xconfigure.height;
            w->bw = e.xconfigure.border_width;
            restack(w, e.xconfigure.above);
            changed = 1;
            break;
        }
        case CirculateNotify: {
            Win *w = find(e.xcirculate.window);
            if (w) {
                int i = index_of(w);
                memmove(&C.wins[i], &C.wins[i + 1], sizeof(Win *) * (C.nwins - i - 1));
                C.nwins--;
                if (e.xcirculate.place == PlaceOnTop) {
                    C.wins[C.nwins] = w;
                } else {
                    memmove(&C.wins[1], &C.wins[0], sizeof(Win *) * C.nwins);
                    C.wins[0] = w;
                }
                C.nwins++;
                changed = 1;
            }
            break;
        }
        case PropertyNotify:
            if (e.xproperty.window == C.root &&
                (e.xproperty.atom == C.a_rootpmap || e.xproperty.atom == C.a_esetroot)) {
                load_wallpaper();
                changed = 1;
            }
            break;
        default:
            break;
        }
    }
    if (changed) C.dirty = 1;
    return changed;
}

/* ------------------------------------------------------------ drawing */

typedef struct {
    GLint rect, screen, mode, win, radius, alpha, dim, border, range, power, angle, c1, c2, opaque, yinv, hasbg,
        tex, noise, bright, contrast, vibrancy;
} Loc;
static Loc L;

static void locs(void) {
    GLuint p = C.prog_main;
    L.rect = U(p, "u_rect");
    L.screen = U(p, "u_screen");
    L.mode = U(p, "u_mode");
    L.win = U(p, "u_win");
    L.radius = U(p, "u_radius");
    L.alpha = U(p, "u_alpha");
    L.dim = U(p, "u_dim");
    L.border = U(p, "u_border");
    L.range = U(p, "u_range");
    L.power = U(p, "u_power");
    L.angle = U(p, "u_angle");
    L.c1 = U(p, "u_c1");
    L.c2 = U(p, "u_c2");
    L.opaque = U(p, "u_opaque");
    L.yinv = U(p, "u_yinv");
    L.hasbg = U(p, "u_hasbg");
    L.tex = U(p, "u_tex");
    L.noise = U(p, "u_noise");
    L.bright = U(p, "u_bright");
    L.contrast = U(p, "u_contrast");
    L.vibrancy = U(p, "u_vibrancy");
}

static void quad_main(float x, float y, float w, float h, float wx, float wy, float ww, float wh) {
    glUniform4f(L.rect, x, y, w, h);
    glUniform4f(L.win, wx, wy, ww, wh);
    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
}

static void use_main(void) {
    glUseProgram(C.prog_main);
    glUniform2f(L.screen, (float)C.sw, (float)C.sh);
    glUniform1i(L.tex, 0);
    glActiveTexture(GL_TEXTURE0);
}

static void blur_behind(float x, float y, float w, float h, float pad) {
    int n = C.blur.passes;
    glDisable(GL_BLEND);
    /* Down: scene -> 1 -> ... -> n, scissored to the window's area. */
    for (int i = 1; i <= n; i++) {
        glBindFramebuffer(GL_FRAMEBUFFER, C.lvl_fbo[i]);
        glViewport(0, 0, C.lvl_w[i], C.lvl_h[i]);
        float s = 1.0f / (1 << i);
        glScissor((int)((x - pad) * s), (int)((C.sh - y - h - pad) * s), (int)((w + 2 * pad) * s) + 2,
                  (int)((h + 2 * pad) * s) + 2);
        glUseProgram(C.prog_down);
        glUniform1i(U(C.prog_down, "u_tex"), 0);
        glUniform2f(U(C.prog_down, "u_half"), 0.5f / C.lvl_w[i - 1], 0.5f / C.lvl_h[i - 1]);
        glUniform1f(U(C.prog_down, "u_off"), C.blur.size);
        glBindTexture(GL_TEXTURE_2D, C.lvl_tex[i - 1]);
        glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
    }
    for (int i = n - 1; i >= 1; i--) {
        glBindFramebuffer(GL_FRAMEBUFFER, C.lvl_fbo[i]);
        glViewport(0, 0, C.lvl_w[i], C.lvl_h[i]);
        float s = 1.0f / (1 << i);
        glScissor((int)((x - pad) * s), (int)((C.sh - y - h - pad) * s), (int)((w + 2 * pad) * s) + 2,
                  (int)((h + 2 * pad) * s) + 2);
        glUseProgram(C.prog_up);
        glUniform1i(U(C.prog_up, "u_tex"), 0);
        glUniform2f(U(C.prog_up, "u_half"), 0.5f / C.lvl_w[i + 1], 0.5f / C.lvl_h[i + 1]);
        glUniform1f(U(C.prog_up, "u_off"), C.blur.size);
        glBindTexture(GL_TEXTURE_2D, C.lvl_tex[i + 1]);
        glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
    }
    glBindFramebuffer(GL_FRAMEBUFFER, C.scene_fbo);
    glViewport(0, 0, C.sw, C.sh);
    glEnable(GL_BLEND);
}

/* Scissor to this frame's damage, intersected with the item's clip. */
static void apply_scissor(const ekc_item *it) {
    Box b = C.dmg;
    if (it && it->clip_w > 0) b = box_meet(b, box_rect(it->clip_x, it->clip_y, it->clip_w, it->clip_h));
    glEnable(GL_SCISSOR_TEST);
    if (box_is_empty(b)) {
        glScissor(0, 0, 0, 0);
        return;
    }
    int x0 = (int)floorf(b.x0), y0 = (int)floorf(b.y0), x1 = (int)ceilf(b.x1), y1 = (int)ceilf(b.y1);
    glScissor(x0, C.sh - y1, x1 - x0, y1 - y0);
}

/* Items sorted by xid, so each window finds its item in O(log n). */
static const ekc_item **sorted_items;
static int sorted_cap;

static int cmp_item(const void *a, const void *b) {
    Window x = (*(const ekc_item *const *)a)->xid, y = (*(const ekc_item *const *)b)->xid;
    return x < y ? -1 : x > y;
}

static void sort_items(const ekc_item *items, int count) {
    if (count > sorted_cap) {
        sorted_cap = count * 2;
        sorted_items = realloc(sorted_items, sizeof *sorted_items * sorted_cap);
    }
    for (int i = 0; i < count; i++) sorted_items[i] = &items[i];
    qsort(sorted_items, count, sizeof *sorted_items, cmp_item);
}

static const ekc_item *item_for(int count, Window id) {
    int lo = 0, hi = count - 1;
    while (lo <= hi) {
        int mid = (lo + hi) / 2;
        Window x = sorted_items[mid]->xid;
        if (x == id) return sorted_items[mid];
        if (x < id) lo = mid + 1;
        else hi = mid - 1;
    }
    return NULL;
}

/* Mirror of draw_window's decisions: is it drawn, what can it touch
 * (`box`, shadow and border included), and what it fully covers (`solid`). */
static int window_extent(Win *w, const ekc_item *it, Box *box, Box *solid, Box *blur) {
    *box = *solid = *blur = box_empty();
    if (w->input_only || (it && it->hidden) || !w->ready || !w->tex) return 0;
    if ((w->zombie || !w->mapped) && !it) return 0;
    float x, y, ww, hh, alpha = 1, radius = 0, margin = 2;
    int opaque = !w->argb;
    if (it) {
        x = it->x, y = it->y, ww = it->w, hh = it->h, alpha = it->alpha, radius = it->radius;
        if (it->opaque) opaque = 1;
        float sh = it->shadow_range > 0.5f ? it->shadow_range + fmaxf(fabsf(it->shadow_dx), fabsf(it->shadow_dy)) : 0;
        margin += fmaxf(sh, it->border);
    } else {
        x = w->x, y = w->y, ww = w->w + 2 * w->bw, hh = w->h + 2 * w->bw;
    }
    if (ww < 1 || hh < 1 || alpha <= 0.001f) return 0;
    if (x > C.sw || y > C.sh || x + ww < 0 || y + hh < 0) return 0;
    Box clip = box_rect(-1e8f, -1e8f, 2e8f, 2e8f);
    if (it && it->clip_w > 0) clip = box_rect(it->clip_x, it->clip_y, it->clip_w, it->clip_h);
    *box = box_meet(box_rect(x - margin, y - margin, ww + 2 * margin, hh + 2 * margin), clip);
    if (box_is_empty(*box)) return 0;
    if (opaque && alpha >= 0.999f) {
        float in = radius > 0 ? radius : 0;
        *solid = box_meet(box_rect(x + in, y + in, ww - 2 * in, hh - 2 * in), clip);
    }
    int translucent = !opaque || alpha < 0.999f;
    if (it && it->blur == 1 && translucent && C.blur.passes > 0) {
        float pad = (float)(C.blur.size * (2 << C.blur.passes));
        *blur = box_rect(x - pad, y - pad, ww + 2 * pad, hh + 2 * pad);
    }
    return 1;
}

/* Wallpaper (or gradient) over the whole target, scissor permitting. */
static void draw_background(void) {
    glDisable(GL_BLEND);
    use_main();
    glUniform1i(L.mode, 4);
    float top[4], bot[4];
    color4(C.bg_top, top);
    color4(C.bg_bottom, bot);
    glUniform4fv(L.c1, 1, top);
    glUniform4fv(L.c2, 1, bot);
    glUniform1i(L.hasbg, C.wall_tex != 0);
    glUniform1i(L.yinv, C.wall_yinv);
    if (C.wall_tex) glBindTexture(GL_TEXTURE_2D, C.wall_tex);
    quad_main(0, 0, (float)C.sw, (float)C.sh, 0, 0, (float)C.sw, (float)C.sh);
    glEnable(GL_BLEND);
}

/* The blurred background that tiled windows show through (blur mode 2).
 * Rebuilt only when the wallpaper, colours, blur or screen size change, so
 * tiled glass costs one texture read per pixel and never chains damage. */
static void update_bg_blur(void) {
    if (!C.bg_dirty || C.blur.passes < 1) return;
    glBindFramebuffer(GL_FRAMEBUFFER, C.scene_fbo);
    glViewport(0, 0, C.sw, C.sh);
    glDisable(GL_SCISSOR_TEST);
    draw_background();
    glEnable(GL_SCISSOR_TEST);
    blur_behind(0, 0, (float)C.sw, (float)C.sh, 0);
    glDisable(GL_SCISSOR_TEST);
    glBindFramebuffer(GL_READ_FRAMEBUFFER, C.lvl_fbo[1]);
    glBindFramebuffer(GL_DRAW_FRAMEBUFFER, C.bg_fbo);
    glBlitFramebuffer(0, 0, C.lvl_w[1], C.lvl_h[1], 0, 0, C.lvl_w[1], C.lvl_h[1], GL_COLOR_BUFFER_BIT, GL_NEAREST);
    glBindFramebuffer(GL_FRAMEBUFFER, C.scene_fbo);
    C.bg_dirty = 0;
    C.full = 1; /* the scene target was used as scratch */
}

static void draw_window(Win *w, const ekc_item *it) {
    if (!w->tex) return;
    if (w->need_rebind) rebind(w);
    float x, y, ww, hh, alpha = 1, radius = 0, dim = 0;
    int opaque = !w->argb;
    if (it) {
        x = it->x;
        y = it->y;
        ww = it->w;
        hh = it->h;
        alpha = it->alpha;
        radius = it->radius;
        dim = it->dim;
        if (it->opaque) opaque = 1;
    } else {
        x = w->x;
        y = w->y;
        ww = w->w + 2 * w->bw;
        hh = w->h + 2 * w->bw;
    }
    if (ww < 1 || hh < 1 || alpha <= 0.001f) return;
    if (x > C.sw || y > C.sh || x + ww < 0 || y + hh < 0) return;
    apply_scissor(it);
    use_main();
    glUniform1f(L.radius, radius);
    glUniform1f(L.alpha, alpha);

    if (it && it->shadow_range > 0.5f) {
        float c[4];
        color4(it->shadow_color, c);
        float r = it->shadow_range;
        glUniform1i(L.mode, 2);
        glUniform4fv(L.c1, 1, c);
        glUniform1f(L.range, r);
        glUniform1f(L.power, it->shadow_power > 0 ? it->shadow_power : 3);
        glUniform1i(L.opaque, 1);
        float sx = x + it->shadow_dx - r, sy = y + it->shadow_dy - r;
        quad_main(sx, sy, ww + 2 * r, hh + 2 * r, r, r, ww, hh);
    }
    int translucent = !opaque || alpha < 0.999f;
    if (it && it->blur && translucent && C.blur.passes > 0) {
        int live = it->blur != 2;
        float pad = (float)(C.blur.size * (2 << C.blur.passes));
        if (live) {
            glEnable(GL_SCISSOR_TEST);
            blur_behind(x, y, ww, hh, pad);
            apply_scissor(it);
        }
        use_main();
        glUniform1i(L.mode, 3);
        glUniform1f(L.radius, radius);
        glUniform1f(L.alpha, alpha);
        glUniform1f(L.noise, C.blur.noise);
        glUniform1f(L.bright, C.blur.brightness);
        glUniform1f(L.contrast, C.blur.contrast);
        glUniform1f(L.vibrancy, C.blur.vibrancy);
        glBindTexture(GL_TEXTURE_2D, live ? (C.blur.passes >= 1 ? C.lvl_tex[1] : C.scene_tex) : C.bg_tex);
        quad_main(x, y, ww, hh, 0, 0, ww, hh);
    }
    glUniform1i(L.mode, 0);
    glUniform1i(L.opaque, opaque);
    glUniform1i(L.yinv, w->y_inverted);
    glUniform1f(L.dim, dim);
    glBindTexture(GL_TEXTURE_2D, w->tex);
    quad_main(x, y, ww, hh, 0, 0, ww, hh);

    if (it && it->border > 0.01f) {
        float a[4], b[4];
        color4(it->border_a, a);
        color4(it->border_b, b);
        float bw = it->border;
        glUniform1i(L.mode, 1);
        glUniform4fv(L.c1, 1, a);
        glUniform4fv(L.c2, 1, b);
        glUniform1f(L.border, bw);
        glUniform1f(L.angle, it->border_angle);
        quad_main(x - bw, y - bw, ww + 2 * bw, hh + 2 * bw, bw, bw, ww, hh);
    }
}

int64_t ekc_frame(const ekc_item *items, int count) {
    if (!C.ok || C.suspended) return 0;
    double t0 = now_s();
    if (!L.rect) locs();
    glBindVertexArray(C.vao);
    update_bg_blur();
    sort_items(items, count);

    /* ---- damage: what changed since the last frame ---- */
    static Box *boxes, *solids, *blurs;
    static const ekc_item **its;
    static int *drawn, cap;
    if (C.nwins > cap) {
        cap = C.nwins * 2;
        boxes = realloc(boxes, sizeof *boxes * cap);
        solids = realloc(solids, sizeof *solids * cap);
        blurs = realloc(blurs, sizeof *blurs * cap);
        its = realloc(its, sizeof *its * cap);
        drawn = realloc(drawn, sizeof *drawn * cap);
    }
    Box screen = box_rect(0, 0, (float)C.sw, (float)C.sh);
    Box D = C.acc;
    C.acc = box_empty();
    for (int i = 0; i < C.nwins; i++) {
        Win *w = C.wins[i];
        const ekc_item *it = w->input_only ? NULL : item_for(count, w->id);
        its[i] = it;
        w->referenced = it != NULL;
        drawn[i] = window_extent(w, it, &boxes[i], &solids[i], &blurs[i]);
        int changed = w->content_dmg || drawn[i] != w->last_drawn || (it != NULL) != w->had_item ||
                      (drawn[i] && !box_eq(boxes[i], w->last_box)) ||
                      (it && memcmp(it, &w->last_item, sizeof *it) != 0);
        if (changed) {
            if (w->last_drawn) D = box_union(D, w->last_box);
            if (drawn[i]) D = box_union(D, boxes[i]);
        }
        w->content_dmg = 0;
        w->last_drawn = drawn[i];
        w->last_box = boxes[i];
        w->had_item = it != NULL;
        if (it) w->last_item = *it;
    }
    if (C.full || C.no_partial) D = screen;
    /* A blurred window samples everything behind it (plus padding): if any
     * of that is redrawn, all of it must be, or the blur reads stale pixels. */
    for (int grew = 1; grew && !box_is_empty(D);) {
        grew = 0;
        for (int i = 0; i < C.nwins; i++) {
            if (!drawn[i] || box_is_empty(blurs[i]) || !box_hit(blurs[i], D)) continue;
            Box u = box_union(D, blurs[i]);
            if (!box_eq(u, D)) {
                D = u;
                grew = 1;
            }
        }
    }
    D = box_meet(D, screen);
    C.full = 0;

    if (box_is_empty(D)) {
        /* Nothing changed on screen: no GL work and no swap. */
        goto zombies;
    }
    C.dmg = D;
    C.frames_drawn++;
    C.area_drawn += (double)(D.x1 - D.x0) * (D.y1 - D.y0);

    glBindVertexArray(C.vao);
    glBindFramebuffer(GL_FRAMEBUFFER, C.scene_fbo);
    glViewport(0, 0, C.sw, C.sh);
    glEnable(GL_BLEND);
    glBlendFunc(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);

    /* Occlusion: a window is skipped when one opaque window above it covers
     * everything of it that lies in the damage. */
    int bg_covered = 0;
    for (int j = 0; j < C.nwins && !bg_covered; j++)
        if (drawn[j] && box_contains(solids[j], D)) bg_covered = 1;

    if (!bg_covered) {
        apply_scissor(NULL);
        draw_background();
    }

    for (int i = 0; i < C.nwins; i++) {
        if (!drawn[i] || !box_hit(boxes[i], D)) continue;
        Box need = box_meet(boxes[i], D);
        int hidden = 0;
        for (int j = i + 1; j < C.nwins && !hidden; j++)
            if (drawn[j] && box_contains(solids[j], need)) hidden = 1;
        if (hidden) continue;
        draw_window(C.wins[i], its[i]);
    }
    glDisable(GL_SCISSOR_TEST);

    glBindFramebuffer(GL_READ_FRAMEBUFFER, C.scene_fbo);
    glBindFramebuffer(GL_DRAW_FRAMEBUFFER, 0);
    glBlitFramebuffer(0, 0, C.sw, C.sh, 0, 0, C.sw, C.sh, GL_COLOR_BUFFER_BIT, GL_NEAREST);
    glXSwapBuffers(C.dpy, C.glxwin);

zombies:;
    /* Free zombies nobody animates any more. */
    double now = now_s();
    for (int i = C.nwins - 1; i >= 0; i--) {
        Win *w = C.wins[i];
        if (!w->zombie || w->referenced || now - w->zombie_since < ZOMBIE_GRACE) continue;
        if (w->destroyed) {
            remove_window(w);
        } else {
            release_texture(w);
            w->ready = 0;
            w->zombie = 0;
        }
    }
    XFlush(C.dpy);
    C.dirty = 0;
    return (int64_t)((now_s() - t0) * 1e6);
}

/* ---------------------------------------------------------- suspension */

void ekc_suspend(int on) {
    if (!C.ok || on == C.suspended) return;
    if (on) {
        for (int i = 0; i < C.nwins; i++) {
            release_texture(C.wins[i]);
            C.wins[i]->ready = 0;
        }
        drop_gl_window();
        XCompositeUnredirectSubwindows(C.dpy, C.root, CompositeRedirectManual);
        XCompositeReleaseOverlayWindow(C.dpy, C.root);
        C.suspended = 1;
    } else {
        char err[64];
        XCompositeRedirectSubwindows(C.dpy, C.root, CompositeRedirectManual);
        if (grab_overlay(err, sizeof err) == 0 && make_gl_window(err, sizeof err) == 0) {
            set_swap_interval();
            if (C.targets_stale) {
                make_targets();
                load_wallpaper();
                C.targets_stale = 0;
            }
        } else {
            fprintf(stderr, "ekkisuwm: compositor resume failed: %s\n", err);
        }
        C.suspended = 0;
        for (int i = 0; i < C.nwins; i++) {
            Win *w = C.wins[i];
            if (w->mapped && !w->input_only) {
                rename_pixmap(w);
                w->ready = w->glx != 0;
            }
        }
        C.dirty = 1;
        C.full = 1;
    }
    XFlush(C.dpy);
}
