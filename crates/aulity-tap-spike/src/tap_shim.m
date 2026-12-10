#import "tap_shim.h"

#import <CoreAudio/AudioHardwareTapping.h>
#import <CoreAudio/CATapDescription.h>
#import <Foundation/Foundation.h>

/// Reads one CoreAudio property in the global scope.
static OSStatus ReadProperty(AudioObjectID object, AudioObjectPropertySelector selector,
                             UInt32 *ioSize, void *outData) {
    AudioObjectPropertyAddress address = {
        selector, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
    return AudioObjectGetPropertyData(object, &address, 0, NULL, ioSize, outData);
}

static OSStatus ReadSystemProperty(AudioObjectPropertySelector selector, UInt32 *ioSize,
                                   void *outData) {
    return ReadProperty(kAudioObjectSystemObject, selector, ioSize, outData);
}

static OSStatus ReadProcessObjectForPID(pid_t pid, AudioObjectID *outProcess) {
    AudioObjectPropertyAddress address = {kAudioHardwarePropertyTranslatePIDToProcessObject,
                                          kAudioObjectPropertyScopeGlobal,
                                          kAudioObjectPropertyElementMain};
    AudioObjectID process = kAudioObjectUnknown;
    UInt32 size = sizeof(process);
    // Translation properties take the lookup key as a qualifier rather than as a selector.
    pid_t qualifier = pid;
    OSStatus status = AudioObjectGetPropertyData(kAudioObjectSystemObject, &address,
                                                 sizeof(qualifier), &qualifier, &size, &process);
    if (status == noErr) {
        *outProcess = process;
    }
    return status;
}

static OSStatus ReadDefaultOutputUID(CFStringRef *outUID) {
    AudioObjectID output = kAudioObjectUnknown;
    UInt32 size = sizeof(output);
    OSStatus status =
        ReadSystemProperty(kAudioHardwarePropertyDefaultOutputDevice, &size, &output);
    if (status != noErr) {
        return status;
    }

    size = sizeof(CFStringRef);
    return ReadProperty(output, kAudioDevicePropertyDeviceUID, &size, outUID);
}

int32_t AulityListProcesses(void) {
    @autoreleasepool {
        UInt32 size = 0;
        OSStatus status =
            AudioObjectGetPropertyDataSize(kAudioObjectSystemObject,
                                           &(AudioObjectPropertyAddress){
                                               kAudioHardwarePropertyProcessObjectList,
                                               kAudioObjectPropertyScopeGlobal,
                                               kAudioObjectPropertyElementMain},
                                           0, NULL, &size);
        if (status != noErr) {
            return status;
        }

        UInt32 count = size / sizeof(AudioObjectID);
        AudioObjectID *processes = calloc(count, sizeof(AudioObjectID));
        status = ReadSystemProperty(kAudioHardwarePropertyProcessObjectList, &size, processes);
        if (status != noErr) {
            free(processes);
            return status;
        }

        for (UInt32 index = 0; index < count; index++) {
            AudioObjectID process = processes[index];
            pid_t pid = 0;
            UInt32 pidSize = sizeof(pid);
            ReadProperty(process, kAudioProcessPropertyPID, &pidSize, &pid);

            CFStringRef bundle = NULL;
            UInt32 bundleSize = sizeof(bundle);
            ReadProperty(process, kAudioProcessPropertyBundleID, &bundleSize, &bundle);
            char bundleBuffer[256] = {0};
            if (bundle != NULL) {
                CFStringGetCString(bundle, bundleBuffer, sizeof(bundleBuffer),
                                   kCFStringEncodingUTF8);
                CFRelease(bundle);
            }

            UInt32 runningOutput = 0;
            UInt32 runningSize = sizeof(runningOutput);
            ReadProperty(process, kAudioProcessPropertyIsRunningOutput, &runningSize,
                         &runningOutput);

            printf("pid=%d object=%u bundle=%s runningOutput=%u\n", (int)pid, process,
                   bundleBuffer, runningOutput);
        }

        free(processes);
        return noErr;
    }
}

int32_t AulityTapCreateForPID(pid_t pid, AudioObjectID *outTap, AudioObjectID *outAggregate) {
    @autoreleasepool {
        AudioObjectID process = kAudioObjectUnknown;
        OSStatus status = ReadProcessObjectForPID(pid, &process);
        if (status != noErr) {
            return status;
        }

        CATapDescription *tapDescription =
            [[CATapDescription alloc] initStereoMixdownOfProcesses:@[ @(process) ]];
        tapDescription.name = @"AulityTapSpike";
        tapDescription.UUID = [NSUUID UUID];
        tapDescription.privateTap = YES;
        // Muted only while being read: if we stop reading, the app audible again without any
        // cleanup on our side.
        tapDescription.muteBehavior = CATapMutedWhenTapped;

        AudioObjectID tap = kAudioObjectUnknown;
        status = AudioHardwareCreateProcessTap(tapDescription, &tap);
        if (status != noErr) {
            return status;
        }

        CFStringRef outputUID = NULL;
        status = ReadDefaultOutputUID(&outputUID);
        if (status != noErr) {
            AudioHardwareDestroyProcessTap(tap);
            return status;
        }

        // The aggregate carries the tap as input plus the current output as its clock source.
        NSDictionary *aggregateDescription = @{
            @kAudioAggregateDeviceNameKey: @"AulityTapSpike",
            @kAudioAggregateDeviceUIDKey: [[NSUUID UUID] UUIDString],
            @kAudioAggregateDeviceMainSubDeviceKey: (__bridge NSString *)outputUID,
            @kAudioAggregateDeviceIsPrivateKey: @YES,
            @kAudioAggregateDeviceIsStackedKey: @NO,
            @kAudioAggregateDeviceTapAutoStartKey: @YES,
            @kAudioAggregateDeviceSubDeviceListKey: @[
                @{ @kAudioSubDeviceUIDKey: (__bridge NSString *)outputUID }
            ],
            @kAudioAggregateDeviceTapListKey: @[
                @{
                    @kAudioSubTapUIDKey: [tapDescription.UUID UUIDString],
                    @kAudioSubTapDriftCompensationKey: @YES
                }
            ]
        };

        AudioObjectID aggregate = kAudioObjectUnknown;
        status = AudioHardwareCreateAggregateDevice(
            (__bridge CFDictionaryRef)aggregateDescription, &aggregate);
        if (status != noErr) {
            AudioHardwareDestroyProcessTap(tap);
            return status;
        }

        *outTap = tap;
        *outAggregate = aggregate;
        return noErr;
    }
}

int32_t AulityTapDestroy(AudioObjectID tap, AudioObjectID aggregate) {
    OSStatus firstError = noErr;
    if (aggregate != kAudioObjectUnknown) {
        OSStatus status = AudioHardwareDestroyAggregateDevice(aggregate);
        if (status != noErr) {
            firstError = status;
        }
    }
    if (tap != kAudioObjectUnknown) {
        OSStatus status = AudioHardwareDestroyProcessTap(tap);
        if (status != noErr && firstError == noErr) {
            firstError = status;
        }
    }
    return firstError;
}
