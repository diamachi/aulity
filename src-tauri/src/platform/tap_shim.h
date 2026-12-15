#ifndef AULITY_PLATFORM_TAP_SHIM_H
#define AULITY_PLATFORM_TAP_SHIM_H

#include <CoreAudio/CoreAudio.h>
#include <stdint.h>
#include <sys/types.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    pid_t pid;
    pid_t parent_pid;
    AudioObjectID object_id;
    uint32_t running_output;
    char bundle_id[256];
    char app_name[256];
    char parent_bundle_id[256];
    char parent_app_name[256];
} AulityProcessEntry;

typedef struct {
    char uid[256];
    char name[256];
    char transport[64];
    uint32_t is_input;
    uint32_t is_output;
    uint32_t is_default_input;
    uint32_t is_default_output;
    double sample_rate;
} AulityDeviceEntry;

typedef void (*AulityDeviceChangeCallback)(void *ctx);

/// Copies every CoreAudio process object into a heap-allocated array.
/// Call `AulityFreeProcesses` on `outEntries` when finished.
int32_t AulityCopyProcesses(AulityProcessEntry **outEntries, uint32_t *outCount);

/// Frees the array returned by `AulityCopyProcesses`.
void AulityFreeProcesses(AulityProcessEntry *entries);

/// Copies CoreAudio devices with UIDs, names, transport types, and default flags.
int32_t AulityCopyDevices(AulityDeviceEntry **outDevices, uint32_t *outCount);

/// Frees the array returned by `AulityCopyDevices`.
void AulityFreeDevices(AulityDeviceEntry *devices);

/// Registers CoreAudio property listeners for device additions/removals and default changes.
int32_t AulityStartDeviceListener(AulityDeviceChangeCallback callback, void *ctx);

/// Unregisters CoreAudio device property listeners.
void AulityStopDeviceListener(void);

/// Creates a private process tap for one or more PIDs and a private aggregate device.
int32_t AulityTapCreateForPIDs(const pid_t *pids, uint32_t count, const char *bundleID,
                               const char *aggregateName, AudioObjectID *outTap,
                               AudioObjectID *outAggregate);

/// Destroys the aggregate device first, then the tap.
int32_t AulityTapDestroy(AudioObjectID tap, AudioObjectID aggregate);

#ifdef __cplusplus
}
#endif

#endif
