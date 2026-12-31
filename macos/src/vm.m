// Runs a Linux machine with Apple's Virtualization framework. Called from machine.rs.
// Every object is only touched on the machine's own queue, as the framework demands.
#import <CoreServices/CoreServices.h>
#import <Virtualization/Virtualization.h>

@interface Cr8Machine : NSObject
@property dispatch_queue_t queue;
@property VZVirtualMachine *vm;
@end
@implementation Cr8Machine
@end

typedef void (*Done)(void *context, int fd, const char *error);

static void say(Done done, void *context, int fd, NSError *e) {
    NSString *text = e.localizedFailureReason ?: e.localizedDescription;
    done(context, fd, e ? text.UTF8String : NULL);
}

static VZStorageDeviceConfiguration *disk(const char *path, NSString *name, BOOL fixed, NSError **e) {
    NSURL *url = [NSURL fileURLWithPath:@(path)];
    // Cached, because the framework's own choice can damage data on some versions of macOS. Fsync reaches the disk like for any program.
    VZDiskImageStorageDeviceAttachment *a = [[VZDiskImageStorageDeviceAttachment alloc] initWithURL:url readOnly:fixed cachingMode:VZDiskImageCachingModeCached synchronizationMode:VZDiskImageSynchronizationModeFsync error:e];
    if (!a) return nil;
    VZVirtioBlockDeviceConfiguration *d = [[VZVirtioBlockDeviceConfiguration alloc] initWithAttachment:a];
    d.blockDeviceIdentifier = name;
    return d;
}

// Returns the machine, or NULL and calls `done` with the reason. Otherwise `done` is called once it runs or failed to.
void *cr8_vm_start(const char *kernel, const char *initrd, const char *root, const char *data, const char *temp, const char *log, unsigned cpus, uint64_t memory,
                  const char *const *folders, const char *const *names, size_t count, unsigned slots, Done done, void *context) {
    @autoreleasepool {
        NSError *e = nil;
        VZVirtualMachineConfiguration *c = [[VZVirtualMachineConfiguration alloc] init];
        VZLinuxBootLoader *boot = [[VZLinuxBootLoader alloc] initWithKernelURL:[NSURL fileURLWithPath:@(kernel)]];
        boot.initialRamdiskURL = [NSURL fileURLWithPath:@(initrd)];
        // rcu*: the kernel otherwise waits several of its slow ticks whenever a network device or firewall rule comes or goes,
        // which was most of the time that starting and removing a container took.
        // Clearing pages that the machine hands back would make macOS keep them. Programs still only get cleared memory.
        boot.commandLine = @"console=hvc0 quiet loglevel=4 panic=1 init_on_alloc=0 rcupdate.rcu_expedited=1 rcutree.jiffies_till_first_fqs=0 rcutree.jiffies_till_next_fqs=1";
        c.bootLoader = boot;
        c.platform = [[VZGenericPlatformConfiguration alloc] init];
        c.CPUCount = MIN(MAX(cpus, VZVirtualMachineConfiguration.minimumAllowedCPUCount), VZVirtualMachineConfiguration.maximumAllowedCPUCount);
        c.memorySize = MIN(MAX(memory, VZVirtualMachineConfiguration.minimumAllowedMemorySize), VZVirtualMachineConfiguration.maximumAllowedMemorySize);

        NSMutableArray *disks = [NSMutableArray new];
        const char *paths[] = { root, data, temp };
        for (int i = 0; i < 3; i++) {
            if (!paths[i]) continue;
            VZStorageDeviceConfiguration *d = disk(paths[i], @[ @"root", @"data", @"temp" ][i], i == 0, &e);
            if (!d) return say(done, context, -1, e), NULL;
            [disks addObject:d];
        }
        c.storageDevices = disks;

        VZVirtioNetworkDeviceConfiguration *net = [[VZVirtioNetworkDeviceConfiguration alloc] init];
        net.attachment = [[VZNATNetworkDeviceAttachment alloc] init];
        c.networkDevices = @[ net ];
        c.socketDevices = @[ [[VZVirtioSocketDeviceConfiguration alloc] init] ];
        c.entropyDevices = @[ [[VZVirtioEntropyDeviceConfiguration alloc] init] ];
        c.memoryBalloonDevices = @[ [[VZVirtioTraditionalMemoryBalloonDeviceConfiguration alloc] init] ];

        NSFileHandle *out = [NSFileHandle fileHandleForWritingAtPath:@(log)];
        if (out) {
            VZVirtioConsoleDeviceSerialPortConfiguration *port = [[VZVirtioConsoleDeviceSerialPortConfiguration alloc] init];
            port.attachment = [[VZFileHandleSerialPortAttachment alloc] initWithFileHandleForReading:nil fileHandleForWriting:out];
            c.serialPorts = @[ port ];
        }

        NSMutableDictionary *shared = [NSMutableDictionary new];
        for (size_t i = 0; i < count; i++) {
            shared[@(names[i])] = [[VZSharedDirectory alloc] initWithURL:[NSURL fileURLWithPath:@(folders[i])] readOnly:NO];
        }
        VZVirtioFileSystemDeviceConfiguration *mac = [[VZVirtioFileSystemDeviceConfiguration alloc] initWithTag:@"mac"];
        mac.share = [[VZMultipleDirectoryShare alloc] initWithDirectories:shared];
        NSMutableArray *shares = [NSMutableArray arrayWithObject:mac];
        // Empty ones, for folders that are shared while the machine runs. Whoever uses a folder loses it when its share changes, so
        // each of those gets one of its own.
        for (unsigned i = 0; i < slots; i++) [shares addObject:[[VZVirtioFileSystemDeviceConfiguration alloc] initWithTag:[NSString stringWithFormat:@"mac%u", i]]];
        if (VZLinuxRosettaDirectoryShare.availability == VZLinuxRosettaAvailabilityInstalled) {
            VZLinuxRosettaDirectoryShare *r = [[VZLinuxRosettaDirectoryShare alloc] initWithError:nil];
            if (r) {
                VZVirtioFileSystemDeviceConfiguration *d = [[VZVirtioFileSystemDeviceConfiguration alloc] initWithTag:@"rosetta"];
                d.share = r;
                [shares addObject:d];
            }
        }
        c.directorySharingDevices = shares;

        if (![c validateWithError:&e]) return say(done, context, -1, e), NULL;
        Cr8Machine *m = [Cr8Machine new];
        m.queue = dispatch_queue_create("cr8.machine", DISPATCH_QUEUE_SERIAL);
        m.vm = [[VZVirtualMachine alloc] initWithConfiguration:c queue:m.queue];
        dispatch_async(m.queue, ^{
            [m.vm startWithCompletionHandler:^(NSError *error) { say(done, context, -1, error); }];
        });
        return (void *)CFBridgingRetain(m);
    }
}

// `done` gets a connected socket that is the caller's to close.
void cr8_vm_connect(void *machine, uint32_t port, Done done, void *context) {
    Cr8Machine *m = (__bridge Cr8Machine *)machine;
    dispatch_async(m.queue, ^{
        VZVirtioSocketDevice *d = (VZVirtioSocketDevice *)m.vm.socketDevices.firstObject;
        if (m.vm.state != VZVirtualMachineStateRunning || !d) return done(context, -1, "the machine is not running");
        [d connectToPort:port completionHandler:^(VZVirtioSocketConnection *c, NSError *e) {
            if (e) return say(done, context, -1, e);
            int fd = fcntl(c.fileDescriptor, F_DUPFD_CLOEXEC, 0);
            [c close];
            done(context, fd, fd < 0 ? "too many open files" : NULL);
        }];
    });
}

// Puts a folder into one of the empty shares, while the machine runs.
void cr8_vm_share(void *machine, const char *tag, const char *folder) {
    Cr8Machine *m = (__bridge Cr8Machine *)machine;
    dispatch_sync(m.queue, ^{
        for (VZDirectorySharingDevice *d in m.vm.directorySharingDevices) {
            if (![d isKindOfClass:VZVirtioFileSystemDevice.class] || ![((VZVirtioFileSystemDevice *)d).tag isEqualToString:@(tag)]) continue;
            ((VZVirtioFileSystemDevice *)d).share = [[VZSingleDirectoryShare alloc] initWithDirectory:[[VZSharedDirectory alloc] initWithURL:[NSURL fileURLWithPath:@(folder)] readOnly:NO]];
        }
    });
}

int cr8_vm_running(void *machine) {
    Cr8Machine *m = (__bridge Cr8Machine *)machine;
    __block int on;
    dispatch_sync(m.queue, ^{ on = m.vm.state != VZVirtualMachineStateStopped && m.vm.state != VZVirtualMachineStateError; });
    return on;
}

void cr8_vm_memory(void *machine, uint64_t bytes) {
    Cr8Machine *m = (__bridge Cr8Machine *)machine;
    dispatch_async(m.queue, ^{
        VZVirtioTraditionalMemoryBalloonDevice *b = (VZVirtioTraditionalMemoryBalloonDevice *)m.vm.memoryBalloonDevices.firstObject;
        b.targetVirtualMachineMemorySize = bytes;
    });
}

// Pulls the plug, if it still runs, and lets go of the machine.
void cr8_vm_free(void *machine) {
    Cr8Machine *m = CFBridgingRelease(machine);
    dispatch_semaphore_t end = dispatch_semaphore_create(0);
    dispatch_async(m.queue, ^{
        if (!m.vm.canStop) {
            m.vm = nil;
            dispatch_semaphore_signal(end);
            return;
        }
        [m.vm stopWithCompletionHandler:^(NSError *e) {
            m.vm = nil;
            dispatch_semaphore_signal(end);
        }];
    });
    dispatch_semaphore_wait(end, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC));
}

typedef void (*Changed)(void *context, const char *path);

static void changed(ConstFSEventStreamRef stream, void *info, size_t count, void *paths, const FSEventStreamEventFlags *flags, const FSEventStreamEventId *ids) {
    void **c = info;
    for (size_t i = 0; i < count; i++) ((Changed)c[0])(c[1], ((char **)paths)[i]);
}

// Calls `each` for every file that changes in these folders, until cr8_watch_free.
void *cr8_watch(const char *const *folders, size_t count, Changed each, void *context) {
    @autoreleasepool {
        NSMutableArray *list = [NSMutableArray new];
        for (size_t i = 0; i < count; i++) [list addObject:@(folders[i])];
        void **info = malloc(2 * sizeof(void *));
        info[0] = (void *)each;
        info[1] = context;
        FSEventStreamContext c = { .info = info };
        FSEventStreamRef s = FSEventStreamCreate(NULL, changed, &c, (__bridge CFArrayRef)list, kFSEventStreamEventIdSinceNow, 0.05, kFSEventStreamCreateFlagFileEvents | kFSEventStreamCreateFlagNoDefer);
        if (!s) return free(info), NULL;
        dispatch_queue_t q = dispatch_queue_create("cr8.files", DISPATCH_QUEUE_SERIAL);
        FSEventStreamSetDispatchQueue(s, q);
        if (!FSEventStreamStart(s)) {
            FSEventStreamInvalidate(s);
            FSEventStreamRelease(s);
            return free(info), NULL;
        }
        void **both = malloc(3 * sizeof(void *));
        both[0] = s;
        both[1] = info;
        both[2] = (void *)CFBridgingRetain(q);
        return both;
    }
}

void cr8_watch_free(void *watch) {
    void **both = watch;
    FSEventStreamStop(both[0]);
    FSEventStreamInvalidate(both[0]);
    dispatch_queue_t q = CFBridgingRelease(both[2]);
    dispatch_sync(q, ^{}); // a call that is under way ends first
    FSEventStreamRelease(both[0]);
    free(both[1]);
    free(both);
}
