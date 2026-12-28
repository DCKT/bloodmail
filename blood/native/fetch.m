#import <Foundation/Foundation.h>
#include <stdint.h>

// The UI owns the queue on the main thread. A fetch can run during metadata
// sync because the helper only takes the database writer lock when committing.
static NSMutableOrderedSet<NSArray<NSString *> *> *pending;
static NSMutableDictionary<NSArray<NSString *> *, NSTask *> *running;

static void start_fetches(void) {
    while (running.count < 4 && pending.count) {
        NSArray<NSString *> *key = pending.firstObject;
        [pending removeObjectAtIndex:0];
        NSString *selfPath = NSProcessInfo.processInfo.arguments.firstObject;
        NSURL *bin = [NSURL fileURLWithPath:selfPath.stringByResolvingSymlinksInPath];
        NSTask *task = [NSTask new];
        task.executableURL = [bin.URLByDeletingLastPathComponent URLByAppendingPathComponent:@"bloodmail-cli"];
        task.arguments = @[@"fetch-body", key[1]];
        NSMutableDictionary *environment = NSProcessInfo.processInfo.environment.mutableCopy;
        environment[@"RUNE_MAIL_DB"] = key[0];
        task.environment = environment;
        task.standardInput = NSFileHandle.fileHandleWithNullDevice;
        task.standardOutput = NSFileHandle.fileHandleWithNullDevice;
        task.standardError = NSFileHandle.fileHandleWithNullDevice;
        task.terminationHandler = ^(NSTask *finished) {
            dispatch_async(dispatch_get_main_queue(), ^{
                if (running[key] != finished) return;
                [running removeObjectForKey:key];
                start_fetches();
            });
        };
        if ([task launchAndReturnError:nil]) running[key] = task;
    }
}

void rmail_fetch_body(const uint8_t *path, size_t path_len, const uint8_t *id, size_t id_len) {
    @autoreleasepool {
        NSString *db = [[NSString alloc] initWithBytes:path length:path_len encoding:NSUTF8StringEncoding];
        NSString *message = [[NSString alloc] initWithBytes:id length:id_len encoding:NSUTF8StringEncoding];
        if (!db.isAbsolutePath || !message.length) return;
        if (!pending) pending = [NSMutableOrderedSet new];
        if (!running) running = [NSMutableDictionary new];
        NSArray *key = @[db, message];
        if (running[key]) return;
        [pending addObject:key];
        start_fetches();
    }
}

void rmail_cancel_fetches(void) {
    @autoreleasepool {
        [pending removeAllObjects];
        for (NSTask *task in running.allValues) {
            if (task.running) [task terminate];
        }
        [running removeAllObjects];
    }
}
