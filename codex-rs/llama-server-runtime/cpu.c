// Windows 10+ SDK. Observe the launcher's effective limits without changing
// affinity. A logical CPU number or CoreIndex alone is not system-wide.
#ifndef _WIN32_WINNT
#define _WIN32_WINNT 0x0A00
#endif
#include <windows.h>
#include <stdint.h>
#include <stdlib.h>

static int selected(ULONG id, const ULONG *ids, ULONG count) {
    if (!count) return 1;
    for (ULONG i = 0; i < count; ++i) {
        if (ids[i] == id) return 1;
    }
    return 0;
}

static uint32_t job_limit(void) {
    BOOL in_job;
    if (!IsProcessInJob(GetCurrentProcess(), NULL, &in_job)) return 0;
    if (!in_job) return UINT32_MAX;
    JOBOBJECT_CPU_RATE_CONTROL_INFORMATION rate;
    if (!QueryInformationJobObject(NULL, JobObjectCpuRateControlInformation,
                                   &rate, sizeof(rate), NULL)) return 0;
    if (!(rate.ControlFlags & JOB_OBJECT_CPU_RATE_CONTROL_ENABLE)) return UINT32_MAX;
    // Relative scheduling weights do not specify a CPU ceiling.
    if (rate.ControlFlags & JOB_OBJECT_CPU_RATE_CONTROL_WEIGHT_BASED) return UINT32_MAX;
    DWORD percent = (rate.ControlFlags & JOB_OBJECT_CPU_RATE_CONTROL_MIN_MAX_RATE)
                        ? rate.MaxRate : rate.CpuRate;
    if (percent > 10000) return 0;
    return (uint32_t)(((uint64_t)GetActiveProcessorCount(ALL_PROCESSOR_GROUPS)
                      * percent) / 10000);
}

uint32_t local_cpu_cores(uint32_t *logical) {
    *logical = 0;
    HANDLE process = GetCurrentProcess();
    HANDLE thread = GetCurrentThread();
    GROUP_AFFINITY affinity;
    if (!GetThreadGroupAffinity(thread, &affinity)) return 0;
    // Only count the current group, even on hosts spanning multiple groups.
    // Thread affinity is a subset of process affinity in this group.
    ULONG defaults[256], selected_ids[256], ndefaults, nselected;
    if (!GetProcessDefaultCpuSets(process, defaults, 256, &ndefaults) ||
        !GetThreadSelectedCpuSets(thread, selected_ids, 256, &nselected)) return 0;
    ULONG size = 0;
    GetSystemCpuSetInformation(NULL, 0, &size, process, 0);
    if (!size) return 0;
    unsigned char *data = malloc(size);
    if (!data) return 0;
    uint32_t count = 0, threads = 0;
    unsigned char seen[256] = {0};
    ULONG used;
    if (!GetSystemCpuSetInformation((PSYSTEM_CPU_SET_INFORMATION)data,
                                    size, &used, process, 0) || used > size) goto done;
    for (ULONG i = 0; i < used;) {
        PSYSTEM_CPU_SET_INFORMATION cpu = (PSYSTEM_CPU_SET_INFORMATION)(data + i);
        if (used - i < sizeof(*cpu) || cpu->Size < sizeof(*cpu) || cpu->Size > used - i) {
            count = threads = 0;
            break;
        }
        i += cpu->Size;
        if (cpu->Type != CpuSetInformation || cpu->CpuSet.Group != affinity.Group ||
            cpu->CpuSet.LogicalProcessorIndex >= sizeof(KAFFINITY) * 8 ||
            !(affinity.Mask & ((KAFFINITY)1 << cpu->CpuSet.LogicalProcessorIndex)) ||
            (cpu->CpuSet.Allocated && !cpu->CpuSet.AllocatedToTargetProcess) ||
            !selected(cpu->CpuSet.Id, defaults, ndefaults) ||
            !selected(cpu->CpuSet.Id, selected_ids, nselected)) continue;
        ++threads;
        // Count each physical core once, including both efficiency classes.
        if (!seen[cpu->CpuSet.CoreIndex]++) ++count;
    }
done:
    free(data);
    uint32_t limit = job_limit();
    *logical = threads < limit ? threads : limit;
    return count;
}
