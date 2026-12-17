// Horizon depth tool: measures the Vita's folder depth limit and runs depth_dump.skprx, which saves
// the kernel code behind it. Everything goes to ux0:data/horizon-depth (report.txt, dump.txt and
// the module dumps). The test folders it makes are removed again.

#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <psp2/ctrl.h>
#include <psp2/io/dirent.h>
#include <psp2/io/fcntl.h>
#include <psp2/io/stat.h>
#include <psp2/kernel/modulemgr.h>
#include <psp2/kernel/processmgr.h>
#include <taihen.h>

#include "debugScreen.h"

#define TITLE_ID "HZNV00010"
#define OUT_DIR "ux0:data/horizon-depth"
#define KERNEL_MODULE "ux0:app/" TITLE_ID "/depth_dump.skprx"
#define ERR_EXISTS ((int)0x80010011)
#define DEEPEST 14

static SceUID g_report = -1;

static void out(const char *fmt, ...) {
	char text[512];
	va_list ap;
	va_start(ap, fmt);
	vsnprintf(text, sizeof(text), fmt, ap);
	va_end(ap);
	psvDebugScreenPuts(text);
	if (g_report >= 0)
		sceIoWrite(g_report, text, strlen(text));
}

// "ok" or the error code; four rotating buffers so one line can show several results.
static const char *res(int r) {
	static char bufs[4][12];
	static int next;
	char *b = bufs[next++ & 3];
	if (r >= 0)
		snprintf(b, sizeof(bufs[0]), "ok");
	else
		snprintf(b, sizeof(bufs[0]), "0x%08X", (unsigned)r);
	return b;
}

// root + "/dNN" for each level from first to last; `extra` goes in right after root.
static void build(char *dst, size_t size, const char *root, const char *extra, int first, int last) {
	snprintf(dst, size, "%s%s", root, extra);
	for (int level = first; level <= last; level++) {
		size_t len = strlen(dst);
		snprintf(dst + len, size - len, "/d%02d", level);
	}
}

static int open_dir(const char *path) {
	SceUID d = sceIoDopen(path);
	if (d < 0)
		return d;
	sceIoDclose(d);
	return 0;
}

static int write_file(const char *path) {
	SceUID fd = sceIoOpen(path, SCE_O_WRONLY | SCE_O_CREAT | SCE_O_TRUNC, 0666);
	if (fd < 0)
		return fd;
	sceIoWrite(fd, "x", 1);
	sceIoClose(fd);
	return 0;
}

// Makes root/d(L+1)/d(L+2)/... until the Vita refuses, then tries the deepest folder that worked
// through paths with extra components, to tell a count of path parts from a count of real
// folders. root sits `root_level` folders below the device.
static void depth_test(const char *root, int root_level) {
	char path[300], file[320];
	out("\n%s (level %d):\n", root, root_level);
	int r = sceIoMkdir(root, 0777);
	if (r < 0 && r != ERR_EXISTS) {
		out("  can't make it: %s\n", res(r));
		return;
	}
	int deepest_ok = root_level;
	for (int level = root_level + 1; level <= DEEPEST; level++) {
		build(path, sizeof(path), root, "", root_level + 1, level);
		int mk = sceIoMkdir(path, 0777);
		snprintf(file, sizeof(file), "%s/f.txt", path);
		int fw = write_file(file);
		SceIoStat st;
		int gs = sceIoGetstat(path, &st);
		out("  level %2d: mkdir %s, file %s, dopen %s, getstat %s\n", level,
		    mk == ERR_EXISTS ? "exists" : res(mk), res(fw), res(open_dir(path)), res(gs));
		if (mk < 0 && mk != ERR_EXISTS)
			break;
		deepest_ok = level;
	}

	if (deepest_ok >= root_level + 2) {
		static const char *const EXTRAS[] = {"/.", "/d%02d/..", "/", "/./."};
		out("  level %d reached through longer paths:\n", deepest_ok);
		for (unsigned i = 0; i < sizeof(EXTRAS) / sizeof(EXTRAS[0]); i++) {
			char extra[16];
			snprintf(extra, sizeof(extra), EXTRAS[i], root_level + 1);
			build(path, sizeof(path), root, extra, root_level + 1, deepest_ok);
			SceIoStat st;
			int gs = sceIoGetstat(path, &st);
			out("    root + \"%s\": dopen %s, getstat %s\n", extra, res(open_dir(path)), res(gs));
		}
	}

	for (int level = deepest_ok; level > root_level; level--) {
		build(path, sizeof(path), root, "", root_level + 1, level);
		snprintf(file, sizeof(file), "%s/f.txt", path);
		sceIoRemove(file);
		r = sceIoRmdir(path);
		if (r < 0)
			out("  cleanup: can't remove level %d (%s)\n", level, res(r));
	}
	sceIoRmdir(root);
}

static void kernel_dump(void) {
	out("\nKernel dump (" KERNEL_MODULE "):\n");
	sceIoRemove(OUT_DIR "/dump.txt");
	SceUID mod = taiLoadStartKernelModule(KERNEL_MODULE, 0, NULL, 0);
	out("  load: %s\n", res(mod));
	if (mod < 0)
		return;
	int status = 0;
	int r = taiStopUnloadKernelModule(mod, 0, NULL, 0, NULL, &status);
	out("  unload: %s\n", res(r));

	SceUID fd = sceIoOpen(OUT_DIR "/dump.txt", SCE_O_RDONLY, 0);
	if (fd < 0) {
		out("  no dump.txt: %s\n", res(fd));
		return;
	}
	static char text[2048];
	int n = sceIoRead(fd, text, sizeof(text) - 1);
	sceIoClose(fd);
	if (n < 0)
		n = 0;
	text[n] = 0;
	char *list = strstr(text, "kernel modules:");
	if (list) {
		while (list > text && list[-1] != '\n')
			list--;
		*list = 0; // the module list stays in the file
	}
	psvDebugScreenPuts(text);
}

int main(void) {
	psvDebugScreenInit();
	sceIoMkdir("ux0:data", 0777);
	sceIoMkdir(OUT_DIR, 0777);
	g_report = sceIoOpen(OUT_DIR "/report.txt", SCE_O_WRONLY | SCE_O_CREAT | SCE_O_TRUNC, 0666);

	SceKernelSystemSwVersion sw;
	memset(&sw, 0, sizeof(sw));
	sw.size = sizeof(sw);
	int r = sceKernelGetSystemSwVersion(&sw);
	out("Horizon depth tool 1 - firmware %s\n", r < 0 ? res(r) : sw.versionString);

	depth_test("ux0:data/hzdepth", 2);
	depth_test("ur0:data/hzdepth", 2);
	kernel_dump();

	if (g_report >= 0)
		sceIoClose(g_report);
	psvDebugScreenPuts("\nSaved to " OUT_DIR ". Press X or O to quit.\n");

	SceCtrlData pad;
	do {
		sceKernelDelayThread(50 * 1000);
		sceCtrlPeekBufferPositive(0, &pad, 1);
	} while (!(pad.buttons & (SCE_CTRL_CROSS | SCE_CTRL_CIRCLE)));
	sceKernelExitProcess(0);
	return 0;
}
