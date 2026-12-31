#import <Foundation/Foundation.h>
#import <Security/Security.h>

OSStatus sc_keychain(const char *account, const uint8_t *store, uint8_t *load) {
    @autoreleasepool {
        NSMutableDictionary *query = [@{
            (__bridge id)kSecClass: (__bridge id)kSecClassGenericPassword,
            (__bridge id)kSecAttrService: @"org.syncclipboard.vault",
            (__bridge id)kSecAttrSynchronizable: @NO,
            (__bridge id)kSecUseDataProtectionKeychain: @YES,
            (__bridge id)kSecAttrAccount: account ? [NSString stringWithUTF8String:account] : @"probe"
        } mutableCopy];
        if (store) {
            query[(__bridge id)kSecAttrAccessible] = (__bridge id)kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly;
            query[(__bridge id)kSecValueData] = [NSData dataWithBytes:store length:32];
            return SecItemAdd((__bridge CFDictionaryRef)query, NULL);
        }
        if (account && !load) return SecItemDelete((__bridge CFDictionaryRef)query);
        query[(__bridge id)kSecReturnData] = @YES;
        CFTypeRef raw = NULL;
        OSStatus status = SecItemCopyMatching((__bridge CFDictionaryRef)query, &raw);
        NSData *value = CFBridgingRelease(raw);
        if (!account && status == errSecItemNotFound) return errSecSuccess;
        if (status || !load) return status;
        if (value.length != 32) return errSecDecode;
        [value getBytes:load length:32];
        return errSecSuccess;
    }
}
