// depth_dump.skprx: saves the code of the kernel modules that answer file calls, so the check
// behind the Vita's folder depth limit (folders past level 10 below ux0: are refused with
// 0x80010016) can be found and patched. It reads memory and writes files under
// ux0:data/horizon-depth; it changes nothing in the running system.
//
// Loaded and unloaded at run time by the Horizon depth tool app (no config.txt entry, no reboot).

#include <stdarg.h>
#include <psp2kern/kernel/modulemgr.h>
#include <psp2kern/kernel/sysclib.h>
#include <psp2kern/io/fcntl.h>
#include <psp2kern/io/stat.h>
#include <taihen.h>

#define OUT_DIR "ux0:data/horizon-depth"

// The modules on the path of sceIoMkdir / sceIoOpen / sceIoDopen for ux0:.
static const char *const DUMPED[] = {
	"SceIofilemgr", // the syscalls, path parsing, the VFS
	"SceExfatfs",   // the exFAT driver behind ux0: and ur0:
};

static SceUID g_log = -1;
static char g_text[512];
static char g_path[128];
static unsigned char g_chunk[0x1000];
static SceKernelModuleInfo g_info;
static SceUID g_ids[256];

static void say(const char *fmt, ...) {
	va_list ap;
	va_start(ap, fmt);
	int n = vsnprintf(g_text, sizeof(g_text), fmt, ap);
	va_end(ap);
	if (n <= 0 || g_log < 0)
		return;
	if (n >= (int)sizeof(g_text))
		n = sizeof(g_text) - 1;
	ksceIoWrite(g_log, g_text, n);
}

// Copies through a kernel buffer page by page, so the IO layer never sees another module's memory.
static int write_range(const char *path, const void *addr, SceSize size) {
	SceUID fd = ksceIoOpen(path, SCE_O_WRONLY | SCE_O_CREAT | SCE_O_TRUNC, 0666);
	if (fd < 0)
		return fd;
	const unsigned char *p = addr;
	int result = 0;
	while (size > 0) {
		SceSize n = size < sizeof(g_chunk) ? size : sizeof(g_chunk);
		memcpy(g_chunk, p, n);
		int written = ksceIoWrite(fd, g_chunk, n);
		if (written != (int)n) {
			result = written < 0 ? written : -1;
			break;
		}
		p += n;
		size -= n;
	}
	ksceIoClose(fd);
	return result;
}

static int module_info(SceUID modid) {
	memset(&g_info, 0, sizeof(g_info));
	g_info.size = sizeof(g_info);
	return ksceKernelGetModuleInfo(KERNEL_PID, modid, &g_info);
}

static void dump_module(const char *name) {
	tai_module_info_t tai;
	memset(&tai, 0, sizeof(tai));
	tai.size = sizeof(tai);
	int r = taiGetModuleInfoForKernel(KERNEL_PID, name, &tai);
	if (r < 0) {
		say("%s: not found (0x%08X)\n", name, r);
		return;
	}
	r = module_info(tai.modid);
	if (r < 0) {
		say("%s: module info refused (0x%08X)\n", name, r);
		return;
	}
	say("%s: nid 0x%08X, exports 0x%08X-0x%08X, imports 0x%08X-0x%08X\n", name,
	    (unsigned)tai.module_nid, (unsigned)tai.exports_start, (unsigned)tai.exports_end,
	    (unsigned)tai.imports_start, (unsigned)tai.imports_end);
	for (int i = 0; i < 4; i++) {
		SceKernelSegmentInfo *seg = &g_info.segments[i];
		if (seg->memsz == 0)
			continue;
		snprintf(g_path, sizeof(g_path), OUT_DIR "/%s_seg%d_%08X.bin", name, i,
		         (unsigned)(uintptr_t)seg->vaddr);
		r = write_range(g_path, seg->vaddr, seg->memsz);
		say("  seg%d at 0x%08X, 0x%X bytes (0x%X in file), perms 0x%X: %s\n", i,
		    (unsigned)(uintptr_t)seg->vaddr, (unsigned)seg->memsz, (unsigned)seg->filesz,
		    (unsigned)seg->perms, r < 0 ? "write failed" : "saved");
		if (r < 0)
			say("    error 0x%08X\n", r);
	}
}

// Every kernel module and where it sits, to name the targets of the dumped modules' imports.
static void list_modules(void) {
	SceSize num = sizeof(g_ids) / sizeof(g_ids[0]);
	int r = ksceKernelGetModuleList(KERNEL_PID, 0x7FFFFFFF, 1, g_ids, &num);
	if (r < 0) {
		say("module list refused (0x%08X)\n", r);
		return;
	}
	say("\n%u kernel modules:\n", (unsigned)num);
	for (SceSize i = 0; i < num; i++) {
		if (module_info(g_ids[i]) < 0)
			continue;
		say("%-28s", g_info.module_name);
		for (int s = 0; s < 4; s++)
			if (g_info.segments[s].memsz)
				say(" seg%d 0x%08X+0x%X", s, (unsigned)(uintptr_t)g_info.segments[s].vaddr,
				    (unsigned)g_info.segments[s].memsz);
		say("\n");
	}
}

int module_start(SceSize args, void *argp);
int _start(SceSize args, void *argp) __attribute__((weak, alias("module_start")));
int module_start(SceSize args, void *argp) {
	(void)args;
	(void)argp;
	ksceIoMkdir(OUT_DIR, 0777);
	g_log = ksceIoOpen(OUT_DIR "/dump.txt", SCE_O_WRONLY | SCE_O_CREAT | SCE_O_TRUNC, 0666);
	if (g_log < 0)
		return SCE_KERNEL_START_SUCCESS; // the app sees the missing dump.txt
	say("horizon depth dump 1\n");
	for (unsigned i = 0; i < sizeof(DUMPED) / sizeof(DUMPED[0]); i++)
		dump_module(DUMPED[i]);
	list_modules();
	say("done\n");
	ksceIoClose(g_log);
	g_log = -1;
	return SCE_KERNEL_START_SUCCESS;
}

int module_stop(SceSize args, void *argp) {
	(void)args;
	(void)argp;
	return SCE_KERNEL_STOP_SUCCESS;
}
