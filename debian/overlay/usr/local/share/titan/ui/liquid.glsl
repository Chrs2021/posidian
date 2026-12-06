
/* (no comments on the uniform lines: GTK's parser then skips them)
   u_box: the box's width, height (px), the liquid's top (px from the box's
     top), the wave's height (the board's scaleY)
   u_wave: the wave's phase (px), the accent (r, g, b)
   u_check: how much of the check mark is drawn, 0..1 */
uniform vec4 u_box;
uniform vec4 u_wave;
uniform vec4 u_check;

const float PI2 = 6.2831853;

float segment(vec2 p, vec2 a, vec2 b)
{
  vec2 pa = p - a, ba = b - a;
  float h = clamp(dot(pa, ba) / dot(ba, ba), 0.0, 1.0);
  return length(pa - ba * h);
}

void mainImage(out vec4 fragColor, in vec2 fragCoord, in vec2 resolution, in vec2 uv)
{
  vec2 p = fragCoord;
  float top = u_box.z;
  /* the board's wave: an SVG of period 30 px, 2.5 px either side of a line
     5 px under its top, laid 8 px above the liquid and scaled from its
     bottom; it slides 30 px every 700 ms */
  float wy = top + 2.0 - (5.0 + 2.5 * sin(PI2 * (p.x + u_wave.x) / 30.0)) * u_box.w;
  vec4 col = vec4(0.0);
  float liquid = clamp(p.y - wy + 0.5, 0.0, 1.0);
  if (liquid > 0.0) {
    /* white at the surface, the accent at the bottom */
    float t = clamp((p.y - top) / max(u_box.y - top, 1.0), 0.0, 1.0);
    vec3 c = p.y < top ? vec3(1.0) : mix(vec3(1.0), u_wave.yzw, t);
    col = vec4(c, 1.0) * liquid;
  }
  /* the check mark, drawn as the liquid rises: M8 15.5 L13 20.5 L22.5 10 in
     the board's 30 px box, 3.2 px round strokes, along its length */
  float l1 = length(vec2(5.0, 5.0)), l2 = length(vec2(9.5, -10.5));
  float drawn = u_check.x * (l1 + l2);
  vec2 q = p * (30.0 / u_box.x) + vec2(1.5);
  vec2 a = vec2(8.0, 15.5), b = vec2(13.0, 20.5), c2 = vec2(22.5, 10.0);
  float d = 1e3;
  if (drawn > 0.0)
    d = segment(q, a, a + (b - a) * min(1.0, drawn / l1));
  if (drawn > l1)
    d = min(d, segment(q, b, b + (c2 - b) * min(1.0, (drawn - l1) / l2)));
  float ink = clamp(1.6 - d + 0.5, 0.0, 1.0);
  col = mix(col, vec4(0.078, 0.094, 0.129, 1.0), ink);
  fragColor = col;
}
