/* The lock bubble's lens (lock.rs, refract): what's behind the bubble seen
   through it. Near the middle nearly straight through (a touch magnified);
   toward the edge from further out, so the surroundings out to about 1.6
   radii are squeezed into the rim; red, green and blue bend a little
   differently there (the soap bubble's fringe), and it brightens toward the
   rim. The skin follows the membrane.
   (no comments on the uniform lines: GTK's parser then skips them)
   u_f0..u_f4: the skin's offset (a fraction of the radius) as a Fourier
     series: mean, a1, b1, a2, b2, ... a9, b9 (u_f4.w unused)
   u_geo: centre x, y (in the node, px, top-down), radius at rest
   u_clip: the screen in the node (px): x0, y0, x1, y1; the view is clamped
     to it (the CPU lens's edge pixels) */
uniform vec4 u_f0;
uniform vec4 u_f1;
uniform vec4 u_f2;
uniform vec4 u_f3;
uniform vec4 u_f4;
uniform vec4 u_geo;
uniform vec4 u_clip;
uniform sampler2D u_texture1;

/* written out term by term, as in droplet.glsl: an array in a loop went to
   scratch memory on the Mali */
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

/* GTK binds u_texture1 as u_source (its preamble); p is top-down px */
vec3 view(vec2 p, vec2 resolution)
{
  p = clamp(p, u_clip.xy + 0.5, u_clip.zw - 0.5);
  vec2 t = p / resolution;
  return GskTexture(u_source, vec2(t.x, 1.0 - t.y)).rgb;
}

void mainImage(out vec4 fragColor, in vec2 fragCoord, in vec2 resolution, in vec2 uv)
{
  vec2 p = fragCoord;  /* px, top-down, like the uniforms (uv counts up) */
  vec2 d = p - u_geo.xy;
  float dist = length(d);
  float rr = u_geo.z;
  if (dist > 0.0001)
    rr = u_geo.z * (1.0 + skin(d.x / dist, d.y / dist));
  float alpha = clamp(rr - dist + 0.5, 0.0, 1.0);
  if (alpha <= 0.0) {
    fragColor = vec4(0.0);
    return;
  }
  float s = dist / rr;
  float e = s * s * s * s;
  vec3 c;
  if (e < 0.08) {
    c = view(u_geo.xy + d * (0.9 + 0.75 * e), resolution);
  } else {
    c.r = view(u_geo.xy + d * (0.9 + 0.75 * e * 0.94), resolution).r;
    c.g = view(u_geo.xy + d * (0.9 + 0.75 * e), resolution).g;
    c.b = view(u_geo.xy + d * (0.9 + 0.75 * e * 1.07), resolution).b;
  }
  c = min(c * (1.0 + 0.12 * e), vec3(1.0));
  fragColor = vec4(c * alpha, alpha);
}
