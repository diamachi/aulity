#ifndef AULITY_TAP_SHIM_H
#define AULITY_TAP_SHIM_H

#include <CoreAudio/CoreAudio.h>
#include <sys/types.h>

#ifdef __cplusplus
extern "C" {
#endif

/// Prints every CoreAudio process object with its PID, bundle ID and output state.
int32_t AulityListProcesses(void);

/// Creates a private process tap and a private aggregate device that carries it.
///
/// The tap mutes the process only while the tap is being read, so closing the stream restores
/// the app's own audio. The aggregate is named "AulityTapSpike" so cpal can find it.
int32_t AulityTapCreateForPID(pid_t pid, AudioObjectID *outTap, AudioObjectID *outAggregate);

/// Destroys the aggregate device first, then the tap.
int32_t AulityTapDestroy(AudioObjectID tap, AudioObjectID aggregate);

#ifdef __cplusplus
}
#endif

#endif
