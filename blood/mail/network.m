#import <Foundation/Foundation.h>
#import <Security/Security.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static const NSUInteger rmail_http_limit = 64 * 1024 * 1024;

@interface RmailResponse : NSObject <NSURLSessionDataDelegate>
@property(nonatomic, readonly) dispatch_semaphore_t done;
@property(nonatomic, readonly) NSMutableData *data;
@property(nonatomic, readonly) int32_t status;
@end

@implementation RmailResponse
- (instancetype)init {
    if ((self = [super init])) {
        _done = dispatch_semaphore_create(0);
        _data = [NSMutableData new];
    }
    return self;
}

- (void)URLSession:(NSURLSession *)session
              task:(NSURLSessionTask *)task
willPerformHTTPRedirection:(NSHTTPURLResponse *)response
        newRequest:(NSURLRequest *)request
 completionHandler:(void (^)(NSURLRequest *))completionHandler {
    completionHandler(nil);
}

- (void)URLSession:(NSURLSession *)session
          dataTask:(NSURLSessionDataTask *)task
didReceiveResponse:(NSURLResponse *)response
 completionHandler:(void (^)(NSURLSessionResponseDisposition))completionHandler {
    if ([response isKindOfClass:NSHTTPURLResponse.class] &&
        response.expectedContentLength < (int64_t)rmail_http_limit) {
        _status = (int32_t)((NSHTTPURLResponse *)response).statusCode;
        completionHandler(NSURLSessionResponseAllow);
    } else {
        completionHandler(NSURLSessionResponseCancel);
    }
}

- (void)URLSession:(NSURLSession *)session dataTask:(NSURLSessionDataTask *)task didReceiveData:(NSData *)data {
    if (data.length > rmail_http_limit - _data.length) {
        [task cancel];
        return;
    }
    [_data appendData:data];
}

- (void)URLSession:(NSURLSession *)session task:(NSURLSessionTask *)task didCompleteWithError:(NSError *)error {
    if (error) [_data setLength:0];
    dispatch_semaphore_signal(_done);
}
@end

static NSString *rmail_string(const uint8_t *bytes, size_t count) {
    return [[NSString alloc] initWithBytes:bytes length:count encoding:NSUTF8StringEncoding];
}

static bool rmail_offline(void) {
    const char *offline = getenv("RUNE_MAIL_OFFLINE");
    return offline && offline[0] && strcmp(offline, "0") != 0;
}

static uint64_t rmail_retain_data(NSData *data) {
    return (uint64_t)(uintptr_t)CFBridgingRetain(data);
}

uint64_t rmail_http(const uint8_t *url_bytes, size_t url_count,
                    const uint8_t *method_bytes, size_t method_count,
                    const uint8_t *token_bytes, size_t token_count,
                    const uint8_t *type_bytes, size_t type_count,
                    const uint8_t *body_bytes, size_t body_count,
                    int32_t *status) {
    *status = 0;
    if (rmail_offline() || url_count > 32768 || method_count > 8 || token_count > 4096 ||
        type_count > 64 || body_count > rmail_http_limit) return 0;
    @autoreleasepool {
        NSURL *url = [NSURL URLWithString:rmail_string(url_bytes, url_count)];
        if (![url.scheme.lowercaseString isEqualToString:@"https"] || url.user || url.password ||
            url.fragment || (url.port && url.port.integerValue != 443)) return 0;
        NSString *host = url.host.lowercaseString;
        bool gmail = [host isEqualToString:@"gmail.googleapis.com"] && [url.path hasPrefix:@"/gmail/v1/users/me/"];
        bool oauth = ([host isEqualToString:@"oauth2.googleapis.com"] && [url.path isEqualToString:@"/token"]) ||
                     ([host isEqualToString:@"accounts.google.com"] && [url.path isEqualToString:@"/o/oauth2/token"]);
        if (token_count ? !gmail : (!oauth || url.query)) return 0;
        NSString *method = rmail_string(method_bytes, method_count);
        NSString *token = rmail_string(token_bytes, token_count);
        NSString *type = rmail_string(type_bytes, type_count);
        if (!method || !token || !type) return 0;
        NSMutableURLRequest *request = [NSMutableURLRequest requestWithURL:url];
        request.HTTPMethod = method;
        if (token.length) [request setValue:[@"Bearer " stringByAppendingString:token]
                        forHTTPHeaderField:@"Authorization"];
        if (type.length) [request setValue:type forHTTPHeaderField:@"Content-Type"];
        if (body_count) request.HTTPBody = [NSData dataWithBytes:body_bytes length:body_count];
        NSURLSessionConfiguration *configuration = NSURLSessionConfiguration.ephemeralSessionConfiguration;
        configuration.timeoutIntervalForRequest = 30;
        configuration.timeoutIntervalForResource = 35;
        configuration.HTTPShouldSetCookies = NO;
        configuration.HTTPCookieStorage = nil;
        configuration.URLCredentialStorage = nil;
        configuration.URLCache = nil;
        RmailResponse *response = [RmailResponse new];
        NSURLSession *session = [NSURLSession sessionWithConfiguration:configuration delegate:response delegateQueue:nil];
        NSURLSessionDataTask *task = [session dataTaskWithRequest:request];
        [task resume];
        if (dispatch_semaphore_wait(response.done, dispatch_time(DISPATCH_TIME_NOW, 40LL * NSEC_PER_SEC)) != 0) {
            [session invalidateAndCancel];
            return 0;
        }
        [session finishTasksAndInvalidate];
        *status = response.status;
        return response.status ? rmail_retain_data(response.data) : 0;
    }
}

uint64_t rmail_data_count(uint64_t handle) {
    NSData *data = (__bridge NSData *)(void *)(uintptr_t)handle;
    return data.length;
}

void rmail_data_copy(uint64_t handle, uint8_t *bytes, size_t count) {
    NSData *data = (__bridge NSData *)(void *)(uintptr_t)handle;
    if (count && count == data.length) memcpy(bytes, data.bytes, count);
}

void rmail_data_release(uint64_t handle) {
    if (handle) CFRelease((CFTypeRef)(uintptr_t)handle);
}

uint64_t rmail_token_load(const uint8_t *account, size_t account_count) {
    if (rmail_offline() || account_count > UINT32_MAX) return 0;
    @autoreleasepool {
        UInt32 count = 0;
        void *bytes = NULL;
        OSStatus result = SecKeychainFindGenericPassword(NULL, 9, "rune-mail", (UInt32)account_count,
                                                         (const char *)account, &count, &bytes, NULL);
        if (result != errSecSuccess) return 0;
        NSData *data = [NSData dataWithBytes:bytes length:count];
        SecKeychainItemFreeContent(NULL, bytes);
        return rmail_retain_data(data);
    }
}

int32_t rmail_token_store(const uint8_t *account, size_t account_count, const uint8_t *secret, size_t secret_count) {
    if (rmail_offline() || account_count > UINT32_MAX || secret_count > UINT32_MAX) return errSecParam;
    @autoreleasepool {
        SecKeychainItemRef existing = NULL;
        OSStatus result = SecKeychainFindGenericPassword(NULL, 9, "rune-mail", (UInt32)account_count,
                                                         (const char *)account, NULL, NULL, &existing);
        if (result == errSecItemNotFound) {
            return SecKeychainAddGenericPassword(NULL, 9, "rune-mail", (UInt32)account_count, (const char *)account,
                                                  (UInt32)secret_count, secret, NULL);
        }
        if (result == errSecSuccess) {
            result = SecKeychainItemModifyAttributesAndData(existing, NULL, (UInt32)secret_count, secret);
            CFRelease(existing);
        }
        return result;
    }
}

#import <AppKit/AppKit.h>
#import <CommonCrypto/CommonDigest.h>
#include <arpa/inet.h>
#include <fcntl.h>
#include <poll.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

int32_t rmail_login_random(uint8_t *bytes, size_t count) {
    return rmail_offline() ? errSecParam : SecRandomCopyBytes(kSecRandomDefault, count, bytes);
}

void rmail_login_sha256(const uint8_t *bytes, size_t count, uint8_t *out, size_t out_count) {
    if (count <= UINT32_MAX && out_count == CC_SHA256_DIGEST_LENGTH) CC_SHA256(bytes, (CC_LONG)count, out);
}

int32_t rmail_login_listener(uint16_t *port) {
    if (rmail_offline()) return -1;
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    struct sockaddr_in address = {.sin_len = sizeof(address), .sin_family = AF_INET,
                                  .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t size = sizeof(address);
    if (fcntl(fd, F_SETFL, O_NONBLOCK) < 0 || fcntl(fd, F_SETFD, FD_CLOEXEC) < 0 ||
        bind(fd, (struct sockaddr *)&address, size) < 0 ||
        getsockname(fd, (struct sockaddr *)&address, &size) < 0 || listen(fd, 16) < 0) {
        close(fd);
        return -1;
    }
    *port = ntohs(address.sin_port);
    return fd;
}

void rmail_login_close(int32_t fd) {
    if (fd >= 0) close(fd);
}

bool rmail_login_browser(const uint8_t *bytes, size_t count) {
    if (rmail_offline() || count > 32768) return false;
    @autoreleasepool {
        NSURL *url = [NSURL URLWithString:rmail_string(bytes, count)];
        if (![url.scheme.lowercaseString isEqualToString:@"https"] ||
            ![url.host.lowercaseString isEqualToString:@"accounts.google.com"] ||
            !([url.path isEqualToString:@"/o/oauth2/v2/auth"] || [url.path isEqualToString:@"/o/oauth2/auth"]) ||
            url.user || url.password || url.fragment || (url.port && url.port.integerValue != 443)) return false;
        return [NSWorkspace.sharedWorkspace openURL:url];
    }
}

static NSString *rmail_callback_code(const char *head, size_t length, NSString *state, bool *denied) {
    NSString *request = [[NSString alloc] initWithBytes:head length:length encoding:NSASCIIStringEncoding];
    NSArray<NSString *> *parts = [[[request componentsSeparatedByString:@"\r\n"] firstObject] componentsSeparatedByString:@" "];
    if (parts.count != 3 || ![parts[0] isEqualToString:@"GET"] || ![parts[1] hasPrefix:@"/?"]) return nil;
    NSURLComponents *url = [NSURLComponents componentsWithString:parts[1]];
    NSString *returnedState = nil;
    NSString *code = nil;
    NSString *error = nil;
    for (NSURLQueryItem *item in url.queryItems) {
        if ([item.name isEqualToString:@"state"]) {
            if (returnedState || !item.value.length) return nil;
            returnedState = item.value;
        } else if ([item.name isEqualToString:@"code"]) {
            if (code || !item.value.length || item.value.length > 4096) return nil;
            code = item.value;
        } else if ([item.name isEqualToString:@"error"]) {
            if (error || !item.value.length) return nil;
            error = item.value;
        }
    }
    if (![returnedState isEqualToString:state]) return nil;
    *denied = error != nil;
    return *denied ? nil : code;
}

static void rmail_callback_reply(int fd, bool accepted) {
    const char *html = accepted ? "<!doctype html><title>Bloodmail</title><p>You can close this tab and return to Bloodmail.</p>"
                                : "<!doctype html><title>Bloodmail</title><p>Authorization did not complete.</p>";
    char buffer[512];
    int length = snprintf(buffer, sizeof(buffer),
        "HTTP/1.1 %s\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: %zu\r\n"
        "Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n%s",
        accepted ? "200 OK" : "400 Bad Request", strlen(html), html);
    if (length > 0 && length < (int)sizeof(buffer)) (void)send(fd, buffer, (size_t)length, 0);
}

uint64_t rmail_login_callback(int32_t listener, const uint8_t *state_bytes, size_t state_count) {
    if (rmail_offline() || listener < 0) return 0;
    @autoreleasepool {
        NSString *state = rmail_string(state_bytes, state_count);
        if (!state.length) return 0;
        enum { slots = 16, head_limit = 16384 };
        struct pollfd poller[slots + 1] = {{.fd = listener, .events = POLLIN}};
        struct { size_t used; uint64_t deadline; char head[head_limit + 1]; } clients[slots] = {0};
        for (size_t i = 1; i <= slots; i++) poller[i].fd = -1;
        uint64_t deadline = clock_gettime_nsec_np(CLOCK_MONOTONIC) + 180ULL * NSEC_PER_SEC;
        uint64_t result = 0;
        bool denied = false;
        while (!result && !denied && clock_gettime_nsec_np(CLOCK_MONOTONIC) < deadline) {
            if (poll(poller, slots + 1, 200) < 0 && errno != EINTR) break;
            uint64_t now = clock_gettime_nsec_np(CLOCK_MONOTONIC);
            if (poller[0].revents & POLLIN) {
                int fd = accept(listener, NULL, NULL);
                if (fd >= 0) {
                    size_t free_slot = 1;
                    while (free_slot <= slots && poller[free_slot].fd >= 0) free_slot++;
                    if (free_slot > slots || fcntl(fd, F_SETFL, O_NONBLOCK) < 0) {
                        close(fd);
                    } else {
                        int flag = 1;
                        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &flag, sizeof(flag));
                        poller[free_slot] = (struct pollfd){.fd = fd, .events = POLLIN};
                        clients[free_slot - 1].used = 0;
                        clients[free_slot - 1].deadline = now + 5ULL * NSEC_PER_SEC;
                    }
                }
            }
            for (size_t i = 1; i <= slots && !result && !denied; i++) {
                int fd = poller[i].fd;
                if (fd < 0) continue;
                size_t used = clients[i - 1].used;
                char *head = clients[i - 1].head;
                bool drop = now >= clients[i - 1].deadline || (poller[i].revents & (POLLERR | POLLNVAL));
                if (!drop && (poller[i].revents & (POLLIN | POLLHUP))) {
                    ssize_t count = recv(fd, head + used, head_limit - used, 0);
                    if (count > 0) {
                        used += (size_t)count;
                        clients[i - 1].used = used;
                        head[used] = '\0';
                        if (strstr(head, "\r\n\r\n")) {
                            @autoreleasepool {
                                NSString *code = rmail_callback_code(head, used, state, &denied);
                                if (code.length) result = rmail_retain_data([code dataUsingEncoding:NSUTF8StringEncoding]);
                                rmail_callback_reply(fd, result != 0);
                            }
                            drop = true;
                        }
                        if (used == head_limit) drop = true;
                    } else if (count == 0 || (errno != EAGAIN && errno != EINTR)) {
                        drop = true;
                    }
                }
                if (drop) {
                    close(fd);
                    poller[i].fd = -1;
                }
            }
        }
        for (size_t i = 1; i <= slots; i++) if (poller[i].fd >= 0) close(poller[i].fd);
        return result;
    }
}

int32_t rmail_token_remove(const uint8_t *account, size_t count) {
    if (rmail_offline() || !count || count > UINT32_MAX) return errSecParam;
    @autoreleasepool {
        SecKeychainItemRef item = NULL;
        OSStatus result = SecKeychainFindGenericPassword(NULL, 9, "rune-mail", (UInt32)count,
                                                         (const char *)account, NULL, NULL, &item);
        if (result == errSecItemNotFound) return errSecSuccess;
        if (result == errSecSuccess) {
            result = SecKeychainItemDelete(item);
            CFRelease(item);
        }
        return result;
    }
}
