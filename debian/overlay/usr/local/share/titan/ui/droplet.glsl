
/* (no comments on the uniform lines: GTK's parser then skips them)
   u_f0..u_f4: the skin: mean, a1, b1, a2, b2, ... a9, b9; u_f4.w: the
     tilt's shift of the view through the lens, x (px)
   u_geo: centre x, y (in the node, px), radius, pushed down 0..1
   u_shine: x, y, radius; w: the tint's opacity over the view (0.35);
     negative: dyed, a droplet of the accent itself (lighter at the top)
   u_caustic: the tint's accent (r, g, b); w: the tilt's shift, y (px) */
uniform vec4 u_f0;
uniform vec4 u_f1;
uniform vec4 u_f2;
uniform vec4 u_f3;
uniform vec4 u_f4;
uniform vec4 u_geo;
uniform vec4 u_shine;
uniform vec4 u_caustic;

/* the skin's offset in direction (c, s) = (cos a, sin a): its Fourier series,
   the multiples of a by rotation. Written out term by term: with the terms in
   a local array indexed in a loop, the GPU's compiler kept the array in
   scratch memory, and the per-pixel cost made a slider's 89 px thumb drop the
   frame rate to ~30 (f = [mean, a1, b1, ... a9, b9] in u_f0..u_f4) */
float skin(float c1, float s1)
{
  float c2 = c1 * c1 - s1 * s1, s2 = 2.0 * s1 * c1;
  float c3 = c2 * c1 - s2 * s1, s3 = s2 * c1 + c2 * s1;
  float c4 = c3 * c1 - s3 * s1, s4 = s3 * c1 + c3 * s1;
  float c5 = c4 * c1 - s4 * s1, s5 = s4 * c1 + c4 * s1;
  float c6 = c5 * c1 - s5 * s1, s6 = s5 * c1 + c5 * s1;
  float c7 = c6 * c1 - s6 * s1, s7 = s6 * c1 + c6 * s1;
  float c8 = c7 * c1 - s7 * s1, s8 = s7 * c1 + c7 * s1;
  float c9 = c8 * c1 - s8 * s1, s9 = s8 * c1 + c8 * s1;
  return u_f0.x
       + dot(u_f0.yzw, vec3(c1, s1, c2))
       + dot(u_f1, vec4(s2, c3, s3, c4))
       + dot(u_f2, vec4(s4, c5, s5, c6))
       + dot(u_f3, vec4(s6, c7, s7, c8))
       + dot(u_f4.xyz, vec3(s8, c9, s9));
}

/* signed distance to the skin (negative inside), px */
float drop(vec2 p, out float edge_r)
{
  vec2 d = p - u_geo.xy;
  float l = length(d);
  vec2 u = l > 0.001 ? d / l : vec2(1.0, 0.0);
  edge_r = u_geo.z * (1.0 + skin(u.x, u.y));
  return l - edge_r;
}

vec4 over(vec4 top, vec4 under)     /* premultiplied */
{
  return top + under * (1.0 - top.a);
}

/* the shader's first child texture. GTK 4.8 counts a shader's textures from
   its "uniform sampler2D u_textureN" declarations, but its GL renderer binds
   them as u_source, u_source2..4 (in GTK's preamble): u_texture1 is declared
   for the count, unused, and the code reads u_source */
uniform sampler2D u_texture1;

vec4 backdrop(vec2 p, vec2 resolution)
{
  /* p is top-down px (fragCoord's space); texture coordinates count up from
     the bottom, as uv does */
  vec2 t = clamp(p / resolution, vec2(0.0), vec2(1.0));
  return GskTexture(u_source, vec2(t.x, 1.0 - t.y));
}

void mainImage(out vec4 fragColor, in vec2 fragCoord, in vec2 resolution, in vec2 uv)
{
  vec2 p = fragCoord;         /* px, top-down, like the uniforms (uv counts up) */
  float er;
  float d = drop(p, er);
  float inside = clamp(0.5 - d, 0.0, 1.0);          /* 1 px antialiasing */
  float ta = abs(u_shine.w);
  bool dyed = u_shine.w < 0.0;
  /* the board's droplet is R 54: smaller drops get a smaller shadow and
     refracting outline (a slider's 17 px bead), down to half */
  float k = max(u_geo.z / 54.0, 0.5);

  /* the shadow: 0 12px 14px of the water, see-through in the middle, darker
     under the rim, lighter the clearer the drop */
  float ser;
  vec2 sp = p - vec2(0.0, 12.0 * k);
  float sd = drop(sp, ser);
  float st = clamp(length(sp - u_geo.xy) / max(ser, 1.0), 0.0, 1.0);
  float shadow = mix(0.14, 0.30, ta) * (1.0 - smoothstep(-10.0 * k, 14.0 * k, sd))
               * mix(0.35, 1.0, st * st);
  vec4 col = vec4(0.0, 0.0, 0.0, shadow * (1.0 - inside));

  if (inside > 0.0) {
    /* the TitanWater glass (as the nav slider's vial): the view through it
       as it is, under a light tint; within the outline (9 px at R 54) it
       bends outward as through a lens's edge, the channels a little apart */
    vec2 rel = p - u_geo.xy;
    float len = length(rel);
    float t = clamp(len / er, 0.0, 1.0);
    vec2 nrm = len > 0.001 ? rel / len : vec2(0.0, 1.0);
    float rimw = 9.0 * k;
    float band = clamp((d + rimw) / rimw, 0.0, 1.0);
    float bend = band * band * 7.0 * k;
    /* tilted, gravity pulls the water to the low side and the view through
       it shifts: most in the thick middle, none at the rim */
    vec2 q = p + vec2(u_f4.w, u_caustic.w) * (1.0 - t * t) + nrm * bend;
    vec4 bg = backdrop(q, resolution);
    vec3 view = vec3(backdrop(q + nrm * bend * 0.18, resolution).r, bg.g,
                     backdrop(q - nrm * bend * 0.18, resolution).b);
    view = min(view * (1.0 + 0.18 * band), vec3(1.0));
    /* the tint: lit white, the accent coming in toward the bottom */
    float ty = clamp((p.y - (u_geo.y - er)) / max(2.0 * er, 1.0), 0.0, 1.0);
    vec3 tint = dyed ? mix(min(u_caustic.xyz * 1.2 + 0.18, vec3(1.0)), u_caustic.xyz, ty)
                     : mix(vec3(1.0), mix(vec3(1.0), u_caustic.xyz, 0.55), ty * ty);
    /* the view is drawn here (the drop is opaque, its clarity in how much of
       the view comes through); with no backdrop, see-through by alpha */
    vec4 water = bg.a > 0.5 ? vec4(mix(view, tint, ta), 1.0) : vec4(tint, 1.0) * ta;

    /* pushed down: the dimple (dark middle, bright ring), about 0.85 of the
       drop's mean radius */
    float dt = len / max(u_geo.z * (1.0 + u_f0.x) * 0.85, 1.0);
    if (dt < 1.0) {
      float a;
      vec3 dc;
      if (dt < 0.5) { a = mix(0.26, 0.07, dt / 0.5); dc = vec3(0.0); }
      else if (dt < 0.72) { float m = (dt - 0.5) / 0.22; a = mix(0.07, 0.16, m); dc = vec3(m); }
      else { a = mix(0.16, 0.0, (dt - 0.72) / 0.28); dc = vec3(1.0); }
      water = over(vec4(dc * a, a) * u_geo.w, water);
    }

    /* a soft shine toward the light (it follows the tilt) */
    float sh = 0.6 * max(0.0, 1.0 - length(p - u_shine.xy) / max(u_shine.z, 1.0));
    water = over(vec4(vec3(sh), sh), water);
    col = over(water * inside, col);
  }

  /* the rim: a 1.3 px bright stroke */
  float rim = 0.62 * clamp(1.0 - abs(d) / 0.65, 0.0, 1.0);
  col = over(vec4(vec3(rim), rim), col);

  fragColor = col;
}
