#import "tap_shim.h"

#import <AppKit/AppKit.h>
#import <CoreAudio/AudioHardwareTapping.h>
#import <CoreAudio/CATapDescription.h>
#import <Foundation/Foundation.h>
#include <stdlib.h>
#include <string.h>
#include <sys/sysctl.h>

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

static void CopyNSString(NSString *source, char *dest, size_t capacity) {
    if (source == nil || capacity == 0) {
        return;
    }
    const char *utf8 = [source UTF8String];
    if (utf8 != NULL) {
        strlcpy(dest, utf8, capacity);
    }
}

static void ReadParentAndName(pid_t pid, pid_t *outParentPID, char *outName, size_t nameCap) {
    struct kinfo_proc kp;
    size_t len = sizeof(kp);
    int mib[4] = {CTL_KERN, KERN_PROC, KERN_PROC_PID, pid};
    if (sysctl(mib, 4, &kp, &len, NULL, 0) == 0 && len > 0) {
        *outParentPID = kp.kp_eproc.e_ppid;
        if (outName[0] == '\0') {
            strlcpy(outName, kp.kp_proc.p_comm, nameCap);
        }
    }
}

static void FillAppMetadata(pid_t pid, char *bundleBuf, size_t bundleCap, char *nameBuf,
                            size_t nameCap) {
    NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    if (app != nil) {
        if (bundleBuf[0] == '\0') {
            CopyNSString(app.bundleIdentifier, bundleBuf, bundleCap);
        }
        CopyNSString(app.localizedName, nameBuf, nameCap);
    }
}

int32_t AulityCopyProcesses(AulityProcessEntry **outEntries, uint32_t *outCount) {
    if (outEntries == NULL || outCount == NULL) {
        return -50;
    }
    *outEntries = NULL;
    *outCount = 0;

    @autoreleasepool {
        UInt32 size = 0;
        AudioObjectPropertyAddress listAddr = {kAudioHardwarePropertyProcessObjectList,
                                               kAudioObjectPropertyScopeGlobal,
                                               kAudioObjectPropertyElementMain};
        OSStatus status =
            AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &listAddr, 0, NULL, &size);
        if (status != noErr) {
            return status;
        }

        UInt32 count = size / sizeof(AudioObjectID);
        if (count == 0) {
            return noErr;
        }

        AudioObjectID *processes = calloc(count, sizeof(AudioObjectID));
        AulityProcessEntry *entries = calloc(count, sizeof(AulityProcessEntry));
        if (processes == NULL || entries == NULL) {
            free(processes);
            free(entries);
            return -108;
        }

        status = ReadSystemProperty(kAudioHardwarePropertyProcessObjectList, &size, processes);
        if (status != noErr) {
            free(processes);
            free(entries);
            return status;
        }

        UInt32 actualCount = size / sizeof(AudioObjectID);
        if (actualCount > count) {
            actualCount = count;
        }

        for (UInt32 index = 0; index < actualCount; index++) {
            AudioObjectID process = processes[index];
            AulityProcessEntry *entry = &entries[index];
            entry->object_id = process;

            UInt32 pidSize = sizeof(entry->pid);
            ReadProperty(process, kAudioProcessPropertyPID, &pidSize, &entry->pid);

            CFStringRef bundle = NULL;
            UInt32 bundleSize = sizeof(bundle);
            if (ReadProperty(process, kAudioProcessPropertyBundleID, &bundleSize, &bundle) ==
                    noErr &&
                bundle != NULL) {
                CFStringGetCString(bundle, entry->bundle_id, sizeof(entry->bundle_id),
                                   kCFStringEncodingUTF8);
                CFRelease(bundle);
            }

            UInt32 runningSize = sizeof(entry->running_output);
            ReadProperty(process, kAudioProcessPropertyIsRunningOutput, &runningSize,
                         &entry->running_output);

            if (entry->pid > 0) {
                FillAppMetadata(entry->pid, entry->bundle_id, sizeof(entry->bundle_id),
                                entry->app_name, sizeof(entry->app_name));
                ReadParentAndName(entry->pid, &entry->parent_pid, entry->app_name,
                                  sizeof(entry->app_name));

                if (entry->parent_pid > 1) {
                    FillAppMetadata(entry->parent_pid, entry->parent_bundle_id,
                                    sizeof(entry->parent_bundle_id), entry->parent_app_name,
                                    sizeof(entry->parent_app_name));
                }
            }
        }

        free(processes);
        *outEntries = entries;
        *outCount = actualCount;
        return noErr;
    }
}

void AulityFreeProcesses(AulityProcessEntry *entries) {
    free(entries);
}

int32_t AulityTapCreateForPIDs(const pid_t *pids, uint32_t count, const char *bundleID,
                               const char *aggregateName, AudioObjectID *outTap,
                               AudioObjectID *outAggregate) {
    if (pids == NULL || count == 0 || aggregateName == NULL || outTap == NULL ||
        outAggregate == NULL) {
        return -50;
    }

    @autoreleasepool {
        NSMutableArray<NSNumber *> *processObjects = [NSMutableArray arrayWithCapacity:count];
        for (UInt32 i = 0; i < count; i++) {
            AudioObjectID process = kAudioObjectUnknown;
            OSStatus status = ReadProcessObjectForPID(pids[i], &process);
            if (status == noErr && process != kAudioObjectUnknown) {
                [processObjects addObject:@(process)];
            }
        }
        if ([processObjects count] == 0) {
            return -50;
        }

        NSString *name = [NSString stringWithUTF8String:aggregateName];
        CATapDescription *tapDescription =
            [[CATapDescription alloc] initStereoMixdownOfProcesses:processObjects];
        tapDescription.name = name;
        tapDescription.UUID = [NSUUID UUID];
        tapDescription.privateTap = YES;
        tapDescription.muteBehavior = CATapMutedWhenTapped;

        if (@available(macOS 26.0, *)) {
            if (bundleID != NULL && bundleID[0] != '\0') {
                NSString *bundle = [NSString stringWithUTF8String:bundleID];
                if (bundle != nil &&
                    [tapDescription respondsToSelector:NSSelectorFromString(@"setBundleIDs:")]) {
                    [tapDescription setValue:@[bundle] forKey:@"bundleIDs"];
                }
            }
            if ([tapDescription
                    respondsToSelector:NSSelectorFromString(@"setProcessRestoreEnabled:")]) {
                [tapDescription setValue:@YES forKey:@"processRestoreEnabled"];
            }
        }

        AudioObjectID tap = kAudioObjectUnknown;
        OSStatus status = AudioHardwareCreateProcessTap(tapDescription, &tap);
        if (status != noErr) {
            return status;
        }

        CFStringRef outputUID = NULL;
        status = ReadDefaultOutputUID(&outputUID);
        if (status != noErr) {
            AudioHardwareDestroyProcessTap(tap);
            return status;
        }

        NSDictionary *aggregateDescription = @{
            @kAudioAggregateDeviceNameKey: name,
            @kAudioAggregateDeviceUIDKey: [[NSUUID UUID] UUIDString],
            @kAudioAggregateDeviceMainSubDeviceKey: (__bridge NSString *)outputUID,
            @kAudioAggregateDeviceIsPrivateKey: @YES,
            @kAudioAggregateDeviceIsStackedKey: @NO,
            @kAudioAggregateDeviceTapAutoStartKey: @YES,
            @kAudioAggregateDeviceSubDeviceListKey: @[
                @{@kAudioSubDeviceUIDKey: (__bridge NSString *)outputUID}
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
        CFRelease(outputUID);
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

static const char *TransportName(UInt32 transport) {
    switch (transport) {
        case kAudioDeviceTransportTypeBuiltIn:
            return "built-in";
        case kAudioDeviceTransportTypeUSB:
            return "usb";
        case kAudioDeviceTransportTypeBluetooth:
        case kAudioDeviceTransportTypeBluetoothLE:
            return "bluetooth";
        case kAudioDeviceTransportTypeVirtual:
            return "virtual";
        case kAudioDeviceTransportTypeAggregate:
            return "aggregate";
        case kAudioDeviceTransportTypeHDMI:
            return "hdmi";
        case kAudioDeviceTransportTypeDisplayPort:
            return "displayport";
        default:
            return "other";
    }
}

static uint32_t DeviceHasChannels(AudioObjectID device, AudioObjectPropertyScope scope) {
    AudioObjectPropertyAddress addr = {
        kAudioDevicePropertyStreamConfiguration, scope, kAudioObjectPropertyElementMain};
    UInt32 size = 0;
    if (AudioObjectGetPropertyDataSize(device, &addr, 0, NULL, &size) != noErr || size == 0) {
        return 0;
    }
    AudioBufferList *list = malloc(size);
    if (list == NULL) {
        return 0;
    }
    uint32_t has = 0;
    if (AudioObjectGetPropertyData(device, &addr, 0, NULL, &size, list) == noErr) {
        for (UInt32 i = 0; i < list->mNumberBuffers; i++) {
            if (list->mBuffers[i].mNumberChannels > 0) {
                has = 1;
                break;
            }
        }
    }
    free(list);
    return has;
}

static void ReadDeviceString(AudioObjectID device, AudioObjectPropertySelector selector, char *buf,
                             size_t cap) {
    CFStringRef value = NULL;
    UInt32 size = sizeof(value);
    if (ReadProperty(device, selector, &size, &value) == noErr && value != NULL) {
        CFStringGetCString(value, buf, cap, kCFStringEncodingUTF8);
        CFRelease(value);
    }
}

int32_t AulityCopyDevices(AulityDeviceEntry **outDevices, uint32_t *outCount) {
    if (outDevices == NULL || outCount == NULL) {
        return -50;
    }
    *outDevices = NULL;
    *outCount = 0;

    UInt32 size = 0;
    AudioObjectPropertyAddress listAddr = {kAudioHardwarePropertyDevices,
                                           kAudioObjectPropertyScopeGlobal,
                                           kAudioObjectPropertyElementMain};
    OSStatus status =
        AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &listAddr, 0, NULL, &size);
    if (status != noErr) {
        return status;
    }

    UInt32 count = size / sizeof(AudioObjectID);
    if (count == 0) {
        return noErr;
    }

    AudioObjectID *ids = calloc(count, sizeof(AudioObjectID));
    AulityDeviceEntry *entries = calloc(count, sizeof(AulityDeviceEntry));
    if (ids == NULL || entries == NULL) {
        free(ids);
        free(entries);
        return -108;
    }

    status = ReadSystemProperty(kAudioHardwarePropertyDevices, &size, ids);
    if (status != noErr) {
        free(ids);
        free(entries);
        return status;
    }

    AudioObjectID defaultIn = kAudioObjectUnknown;
    AudioObjectID defaultOut = kAudioObjectUnknown;
    UInt32 defSize = sizeof(AudioObjectID);
    ReadSystemProperty(kAudioHardwarePropertyDefaultInputDevice, &defSize, &defaultIn);
    defSize = sizeof(AudioObjectID);
    ReadSystemProperty(kAudioHardwarePropertyDefaultOutputDevice, &defSize, &defaultOut);

    UInt32 actualCount = size / sizeof(AudioObjectID);
    if (actualCount > count) {
        actualCount = count;
    }

    UInt32 written = 0;
    for (UInt32 i = 0; i < actualCount; i++) {
        AudioObjectID dev = ids[i];
        AulityDeviceEntry entry;
        memset(&entry, 0, sizeof(entry));

        ReadDeviceString(dev, kAudioDevicePropertyDeviceUID, entry.uid, sizeof(entry.uid));
        ReadDeviceString(dev, kAudioObjectPropertyName, entry.name, sizeof(entry.name));
        if (strncmp(entry.name, "AulityTap-", 10) == 0) {
            continue;
        }

        UInt32 transport = 0;
        UInt32 tSize = sizeof(transport);
        ReadProperty(dev, kAudioDevicePropertyTransportType, &tSize, &transport);
        strlcpy(entry.transport, TransportName(transport), sizeof(entry.transport));

        Float64 rate = 0.0;
        UInt32 rSize = sizeof(rate);
        ReadProperty(dev, kAudioDevicePropertyNominalSampleRate, &rSize, &rate);
        entry.sample_rate = rate;

        entry.is_input = DeviceHasChannels(dev, kAudioDevicePropertyScopeInput);
        entry.is_output = DeviceHasChannels(dev, kAudioDevicePropertyScopeOutput);
        entry.is_default_input = (dev == defaultIn) ? 1 : 0;
        entry.is_default_output = (dev == defaultOut) ? 1 : 0;

        entries[written++] = entry;
    }

    free(ids);
    *outDevices = entries;
    *outCount = written;
    return noErr;
}

void AulityFreeDevices(AulityDeviceEntry *devices) {
    free(devices);
}

static AulityDeviceChangeCallback gDeviceCallback = NULL;
static void *gDeviceContext = NULL;

static OSStatus DevicePropertyListener(AudioObjectID inObjectID, UInt32 inNumberAddresses,
                                       const AudioObjectPropertyAddress *inAddresses,
                                       void *inClientData) {
    (void)inObjectID;
    (void)inNumberAddresses;
    (void)inAddresses;
    (void)inClientData;
    if (gDeviceCallback != NULL) {
        gDeviceCallback(gDeviceContext);
    }
    return noErr;
}

static const AudioObjectPropertySelector kWatchedSelectors[3] = {
    kAudioHardwarePropertyDevices,
    kAudioHardwarePropertyDefaultOutputDevice,
    kAudioHardwarePropertyDefaultInputDevice,
};

int32_t AulityStartDeviceListener(AulityDeviceChangeCallback callback, void *ctx) {
    AulityStopDeviceListener();
    gDeviceCallback = callback;
    gDeviceContext = ctx;

    for (size_t i = 0; i < 3; i++) {
        AudioObjectPropertyAddress addr = {
            kWatchedSelectors[i], kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
        OSStatus status = AudioObjectAddPropertyListener(
            kAudioObjectSystemObject, &addr, DevicePropertyListener, NULL);
        if (status != noErr) {
            AulityStopDeviceListener();
            return status;
        }
    }
    return noErr;
}

void AulityStopDeviceListener(void) {
    for (size_t i = 0; i < 3; i++) {
        AudioObjectPropertyAddress addr = {
            kWatchedSelectors[i], kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
        AudioObjectRemovePropertyListener(
            kAudioObjectSystemObject, &addr, DevicePropertyListener, NULL);
    }
    gDeviceCallback = NULL;
    gDeviceContext = NULL;
}
