/*
 * Off-screen GPU test (no display needed): EGL surfaceless + GLES2.
 * Renders a colored quad into an FBO, checks the pixels, then times a draw
 * loop of full-screen shaded quads.
 *
 *   gpu-smoke [frames]       BLEND=1: alpha-blend every layer, so hidden
 *                            surface removal can't skip any (real fill rate)
 */
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define W 512
#define H 512

static const char *vs_src =
	"attribute vec2 pos;\n"
	"varying vec2 uv;\n"
	"void main() { uv = pos * 0.5 + 0.5; gl_Position = vec4(pos, 0.0, 1.0); }\n";

/* left half red, right half green, plus some ALU work for the timing loop */
static const char *fs_src =
	"precision mediump float;\n"
	"varying vec2 uv;\n"
	"uniform float t;\n"
	"void main() {\n"
	"  float v = 0.0;\n"
	"  for (int i = 0; i < 16; i++) v += sin(uv.x * float(i) + t) * 0.0;\n"
	"  gl_FragColor = (uv.x < 0.5 ? vec4(1.0, 0.0, 0.0, 1.0) : vec4(0.0, 1.0, 0.0, 1.0)) + vec4(v);\n"
	"}\n";

static GLuint shader(GLenum type, const char *src)
{
	GLuint s = glCreateShader(type);
	GLint ok;
	char log[1024];

	glShaderSource(s, 1, &src, NULL);
	glCompileShader(s);
	glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
	if (!ok) {
		glGetShaderInfoLog(s, sizeof(log), NULL, log);
		fprintf(stderr, "shader: %s\n", log);
		exit(1);
	}
	return s;
}

static double now(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return ts.tv_sec + ts.tv_nsec / 1e9;
}

int main(int argc, char **argv)
{
	int frames = argc > 1 ? atoi(argv[1]) : 300;
	static const GLfloat quad[] = { -1, -1, 1, -1, -1, 1, 1, 1 };
	static const EGLint ctx_attr[] = { EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE };
	static const EGLint cfg_attr[] = { EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
					   EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_NONE };
	PFNEGLGETPLATFORMDISPLAYEXTPROC get_display;
	unsigned char *px;
	EGLDisplay dpy;
	EGLConfig cfg;
	EGLContext ctx;
	EGLint major, minor, n;
	GLuint fbo, tex, prog;
	GLint loc_t;
	double t0, t1;
	int i, bad = 0;

	get_display = (void *)eglGetProcAddress("eglGetPlatformDisplayEXT");
	dpy = get_display(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
	if (!eglInitialize(dpy, &major, &minor)) {
		fprintf(stderr, "eglInitialize failed\n");
		return 1;
	}
	eglBindAPI(EGL_OPENGL_ES_API);
	if (!eglChooseConfig(dpy, cfg_attr, &cfg, 1, &n) || !n)
		cfg = EGL_NO_CONFIG_KHR;
	ctx = eglCreateContext(dpy, cfg, EGL_NO_CONTEXT, ctx_attr);
	if (ctx == EGL_NO_CONTEXT || !eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, ctx)) {
		fprintf(stderr, "context failed: 0x%x\n", eglGetError());
		return 1;
	}
	printf("EGL %d.%d  GL_RENDERER: %s\nGL_VERSION: %s\n", major, minor,
	       glGetString(GL_RENDERER), glGetString(GL_VERSION));

	glGenTextures(1, &tex);
	glBindTexture(GL_TEXTURE_2D, tex);
	glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, W, H, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
	glGenFramebuffers(1, &fbo);
	glBindFramebuffer(GL_FRAMEBUFFER, fbo);
	glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
	if (glCheckFramebufferStatus(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE) {
		fprintf(stderr, "FBO incomplete\n");
		return 1;
	}

	prog = glCreateProgram();
	glAttachShader(prog, shader(GL_VERTEX_SHADER, vs_src));
	glAttachShader(prog, shader(GL_FRAGMENT_SHADER, fs_src));
	glBindAttribLocation(prog, 0, "pos");
	glLinkProgram(prog);
	glUseProgram(prog);
	loc_t = glGetUniformLocation(prog, "t");
	glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, quad);
	glEnableVertexAttribArray(0);
	glViewport(0, 0, W, H);

	/* correctness: one frame, read back */
	glClearColor(0, 0, 1, 1);
	glClear(GL_COLOR_BUFFER_BIT);
	glUniform1f(loc_t, 0.0f);
	glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
	px = malloc(W * H * 4);
	glReadPixels(0, 0, W, H, GL_RGBA, GL_UNSIGNED_BYTE, px);
	for (i = 0; i < W * H; i++) {
		int x = i % W;
		const unsigned char *p = px + i * 4;
		int want_red = x < W / 2;

		if (p[0] != (want_red ? 255 : 0) || p[1] != (want_red ? 0 : 255) ||
		    p[2] != 0 || p[3] != 255)
			bad++;
	}
	printf("readback: %s (%d of %d pixels wrong; left %02x%02x%02x right %02x%02x%02x)\n",
	       bad ? "FAIL" : "ok", bad, W * H, px[0], px[1], px[2],
	       px[(W - 1) * 4], px[(W - 1) * 4 + 1], px[(W - 1) * 4 + 2]);

	/* throughput */
	if (getenv("BLEND")) {
		glEnable(GL_BLEND);
		glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
	}
	glFinish();
	t0 = now();
	for (i = 0; i < frames; i++) {
		glUniform1f(loc_t, i * 0.01f);
		glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
		if (i % 10 == 9)
			glFlush();
	}
	glFinish();
	t1 = now();
	printf("%d %sframes of %dx%d in %.2f s: %.0f fps, %.0f Mpixel/s\n", frames,
	       getenv("BLEND") ? "blended " : "", W, H,
	       t1 - t0, frames / (t1 - t0), frames * (double)W * H / (t1 - t0) / 1e6);

	eglTerminate(dpy);
	return bad ? 1 : 0;
}
