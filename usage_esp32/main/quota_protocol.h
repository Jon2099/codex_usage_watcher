#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define QUOTA_UDP_PORT 39393
#define QUOTA_PACKET_MAX 512
#define QUOTA_KIND_SNAPSHOT 1
#define QUOTA_KIND_REQUEST 2
#define QUOTA_KIND_NO_SNAPSHOT 3

typedef struct {
    uint8_t key[32];
    uint8_t key_id[8];
    uint32_t psa_key_id;
    bool ready;
} quota_crypto_t;

typedef struct {
    uint8_t kind;
    char json[420];
    size_t json_len;
} quota_decoded_t;

bool quota_crypto_init(quota_crypto_t *crypto, const char *base64url_key);
bool quota_packet_encode(quota_crypto_t *crypto, uint8_t kind, const char *json,
                         uint8_t *packet, size_t capacity, size_t *packet_len);
bool quota_packet_decode(quota_crypto_t *crypto, const uint8_t *packet, size_t packet_len,
                         quota_decoded_t *decoded);
