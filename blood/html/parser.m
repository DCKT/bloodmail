#import <Foundation/Foundation.h>
#include <stdlib.h>
#include <string.h>

// The document keeps its nodes alive until Blood frees it. Strings crossing
// the boundary are independent UTF-8 allocations freed by the caller.
static char *copy_string(NSString *string) {
    const char *utf8 = string.UTF8String;
    return utf8 ? strdup(utf8) : NULL;
}

void *rmail_html_parse(const char *text, int length) {
    @autoreleasepool {
        // MIME decoding has already resolved the charset. Parse Unicode text
        // so HTML encoding detection can't reinterpret the UTF-8 bytes.
        NSString *html = [[NSString alloc] initWithBytes:text length:(NSUInteger)length
            encoding:NSUTF8StringEncoding];
        if (!html) return NULL;
        NSXMLDocument *doc = [[NSXMLDocument alloc] initWithXMLString:html
            options:(NSXMLDocumentTidyHTML | NSXMLNodeLoadExternalEntitiesNever) error:NULL];
        return (__bridge_retained void *)doc;
    }
}

void rmail_html_free(void *doc) { (void)CFBridgingRelease(doc); }
void *rmail_html_root(NSXMLDocument *doc) { return (__bridge void *)doc.rootElement; }
void *rmail_html_child(NSXMLNode *node) { return node.childCount ? (__bridge void *)[node childAtIndex:0] : NULL; }
void *rmail_html_next(NSXMLNode *node) { return (__bridge void *)node.nextSibling; }

size_t rmail_html_attribute_count(NSXMLElement *node) {
    @autoreleasepool { return node.attributes.count; }
}

char *rmail_html_attr_name(NSXMLElement *node, size_t index) {
    @autoreleasepool {
        NSXMLNode *attr = node.attributes[index];
        return (attr.URI.length == 0 && ![attr.name containsString:@":"]) ? copy_string(attr.name) : NULL;
    }
}

char *rmail_html_attr_value(NSXMLElement *node, size_t index) {
    @autoreleasepool { return copy_string(node.attributes[index].stringValue); }
}

char *rmail_html_node_name(NSXMLNode *node) {
    @autoreleasepool { return copy_string(node.name); }
}

char *rmail_html_text(NSXMLNode *node) {
    @autoreleasepool { return node.kind == NSXMLTextKind ? copy_string(node.stringValue) : NULL; }
}

int rmail_html_is_element(NSXMLNode *node) {
    @autoreleasepool {
        return node.kind == NSXMLElementKind &&
            (node.URI.length == 0 || [node.URI isEqualToString:@"http://www.w3.org/1999/xhtml"]);
    }
}

size_t rmail_html_length(const char *text) { return text ? strlen(text) : 0; }
void rmail_html_free_string(char *text) { free(text); }
