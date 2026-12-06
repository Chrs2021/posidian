
/* the nav slider's pill: a glass vial of clear, lit liquid, its shape and the
   liquid drawn here (stretching it with a transform would make GTK render
   the node offscreen every frame). What's behind it (the wallpaper and the
   track's glass, the child texture) shows through as it is, under a light
   tint, and bends in a lens-like outline.
   (no comments on the uniform lines: GTK's parser then skips them)
   u_geo: the pill's left and right x, its middle y, its height (node px)
   u_form: the neck (0..1: the middle pinched by that much of the height),
     the accent (r, g, b)
   u_liq: how full (0..1), the surface's tilt (slope), the wave's phase (px),
     its amplitude (px)
   u_look: the tint's opacity over the view (0.35), the refracting outline's
     width (px) and how far it bends the view at the very edge (px); w: 1 for
     an upright vial (a scroll bar: x and y swap, "left and right" are then
     its top and bottom) */
uniform vec4 u_geo;
uniform vec4 u_form;
uniform vec4 u_liq;
uniform vec4 u_look;

/* GTK 4.8 counts textures from these declarations but binds them as
   u_source (see the droplet's shader) */
uniform sampler2D u_texture1;

vec4 over(vec4 top, vec4 under)     /* premultiplied */
{
  return top + under * (1.0 - top.a);
}

vec4 behind(vec2 p, vec2 resolution)
{
  vec2 t = clamp(p / resolution, vec2(0.0), vec2(1.0));
  return GskTexture(u_source, vec2(t.x, 1.0 - t.y));
}

/* signed distance to the pill (negative inside): a capsule whose straight
   part narrows toward the middle by the neck */
float pill(vec2 p)
{
  float L = u_geo.x, R = u_geo.y, cy = u_geo.z, h = u_geo.w;
  float r = h * 0.5;
  float a = L + r, b = max(R - r, a);
  if (p.x < a)
    return length(p - vec2(a, cy)) - r;
  if (p.x > b)
    return length(p - vec2(b, cy)) - r;
  float m = (a + b) * 0.5, hw = max((b - a) * 0.5, 1.0);
  float k = clamp(1.0 - pow((p.x - m) / hw, 2.0), 0.0, 1.0);
  return abs(p.y - cy) - r * (1.0 - u_form.x * k * k);
}

void mainImage(out vec4 fragColor, in vec2 fragCoord, in vec2 resolution, in vec2 uv)
{
  /* upright, the pill's own coordinates have x and y swapped */
  bool up = u_look.w > 0.5;
  vec2 p = up ? fragCoord.yx : fragCoord;
  float cy = u_geo.z, h = u_geo.w, mid = (u_geo.x + u_geo.y) * 0.5;
  float ta = u_look.x;
  float d = pill(p);
  float inside = clamp(0.5 - d, 0.0, 1.0);

  /* its shadow, 0 6px 14px (down the screen), lighter the clearer it is */
  float sd = pill(p - (up ? vec2(6.0, 0.0) : vec2(0.0, 6.0)));
  float sa = mix(0.12, 0.28, ta);
  vec4 col = vec4(0.0, 0.0, 0.0, sa * (1.0 - smoothstep(-7.0, 14.0, sd)) * (1.0 - inside));

  if (inside > 0.0) {
    float top = cy - h * 0.5, bot = cy + h * 0.5;
    float t = clamp((p.y - top) / h, 0.0, 1.0);
    /* the outline: within u_look.y px of it the view bends outward, as
       through a lens's edge, the channels a little apart; inside it, the
       view as it is */
    float a0 = u_geo.x + h * 0.5, b0 = max(u_geo.y - h * 0.5, a0);
    vec2 nrm = p - vec2(clamp(p.x, a0, b0), cy);
    nrm = length(nrm) > 0.001 ? normalize(nrm) : vec2(0.0, 1.0);
    float band = clamp((d + u_look.y) / u_look.y, 0.0, 1.0);
    float bend = band * band * u_look.z;
    vec2 q = p + nrm * bend;
    vec2 dq = nrm * bend * 0.18;
    if (up) {                   /* back to the screen's coordinates */
      q = q.yx;
      dq = dq.yx;
    }
    vec4 bg = behind(q, resolution);
    vec3 view = vec3(behind(q + dq, resolution).r, bg.g, behind(q - dq, resolution).b);
    view = min(view * (1.0 + 0.18 * band), vec3(1.0));     /* brighter toward the edge */

    /* the liquid below its surface: the level for how full, tilted while
       the pill accelerates, with a wave on it */
    float level = bot - u_liq.x * h;
    float ys = level + u_liq.y * (p.x - mid) + u_liq.w * sin(6.2831853 * (p.x + u_liq.z) / 40.0);
    float wet = clamp(p.y - ys + 0.5, 0.0, 1.0);
    /* a light tint over the view: the board's lit white, the accent coming
       in toward the bottom; the empty glass a third of it, and a bright line
       along the surface when it shows */
    vec3 tint = mix(vec3(1.0), mix(vec3(1.0), u_form.yzw, 0.55), t * t);
    vec3 water = mix(view, tint, ta);
    vec3 glass = mix(view, vec3(1.0), ta * 0.33);
    float crest = 0.35 * clamp(1.0 - abs(p.y - ys) / 1.5, 0.0, 1.0) * step(u_liq.x, 0.995);
    water = min(water + crest, vec3(1.0));

    vec4 inner;
    if (bg.a > 0.5) {
      /* the view is drawn here, so the vial is opaque: its transparency is
         in how much of the view comes through */
      inner = vec4(mix(glass, water, wet), 1.0);
    } else {
      /* no backdrop given: see-through by alpha over what's under */
      inner = over(vec4(tint, 1.0) * ta * wet, vec4(1.0) * ta * 0.33);
    }
    col = over(inner * inside, col);
    /* the rim: bright along the top (inset 0 1px 0 #fff), softer below */
    float edge = clamp(1.0 - abs(d + 0.6) / 0.9, 0.0, 1.0);
    float rim = edge * mix(0.95, 0.40, t);
    col = over(vec4(vec3(rim), rim), col);
  }
  fragColor = col;
}
