#include "quota_protocol.h"

#include <string.h>

#include "esp_random.h"
#include "psa/crypto.h"

#define HEADER_LEN 28
#define TAG_LEN 16

static const uint8_t MAGIC[4] = {'C', 'Q', 'U', 'D'};
static const uint8_t VERSION = 1;
static const char KEY_CONTEXT[] = "usage-listener/key-id/v1";

static int base64url_value(char value) {
    if (value >= 'A' && value <= 'Z') return value - 'A';
    if (value >= 'a' && value <= 'z') return value - 'a' + 26;
    if (value >= '0' && value <= '9') return value - '0' + 52;
    if (value == '-' || value == '+') return 62;
    if (value == '_' || value == '/') return 63;
    return -1;
}

static bool decode_key(const char *source, uint8_t output[32]) {
    const char prefix[] = "base64url:";
    if (strncmp(source, prefix, sizeof(prefix) - 1) == 0) source += sizeof(prefix) - 1;
    size_t out = 0;
    uint32_t accumulator = 0;
    int bits = 0;
    for (; *source != '\0' && *source != '='; ++source) {
        int value = base64url_value(*source);
        if (value < 0) return false;
        accumulator = (accumulator << 6) | (uint32_t)value;
        bits += 6;
        if (bits >= 8) {
            bits -= 8;
            if (out >= 32) return false;
            output[out++] = (uint8_t)(accumulator >> bits);
            accumulator &= (1u << bits) - 1u;
        }
    }
    return out == 32;
}

bool quota_crypto_init(quota_crypto_t *crypto, const char *base64url_key) {
    memset(crypto, 0, sizeof(*crypto));
    if (!decode_key(base64url_key, crypto->key)) return false;
    if (psa_crypto_init() != PSA_SUCCESS) return false;

    uint8_t key_id_input[(sizeof(KEY_CONTEXT) - 1) + 32];
    memcpy(key_id_input, KEY_CONTEXT, sizeof(KEY_CONTEXT) - 1);
    memcpy(key_id_input + sizeof(KEY_CONTEXT) - 1, crypto->key, 32);
    uint8_t hash[32];
    size_t hash_len = 0;
    if (psa_hash_compute(PSA_ALG_SHA_256, key_id_input, sizeof(key_id_input), hash,
                         sizeof(hash), &hash_len) != PSA_SUCCESS || hash_len != sizeof(hash)) {
        return false;
    }
    memcpy(crypto->key_id, hash, sizeof(crypto->key_id));

    psa_key_attributes_t attributes = PSA_KEY_ATTRIBUTES_INIT;
    psa_set_key_usage_flags(&attributes, PSA_KEY_USAGE_ENCRYPT | PSA_KEY_USAGE_DECRYPT);
    psa_set_key_algorithm(&attributes, PSA_ALG_GCM);
    psa_set_key_type(&attributes, PSA_KEY_TYPE_AES);
    psa_set_key_bits(&attributes, 256);
    psa_key_id_t key_id = 0;
    psa_status_t status = psa_import_key(&attributes, crypto->key, sizeof(crypto->key), &key_id);
    psa_reset_key_attributes(&attributes);
    if (status != PSA_SUCCESS) return false;
    crypto->psa_key_id = (uint32_t)key_id;
    crypto->ready = true;
    return true;
}

bool quota_packet_encode(quota_crypto_t *crypto, uint8_t kind, const char *json,
                         uint8_t *packet, size_t capacity, size_t *packet_len) {
    if (!crypto->ready || (kind < QUOTA_KIND_SNAPSHOT || kind > QUOTA_KIND_NO_SNAPSHOT)) return false;
    size_t plaintext_len = strlen(json);
    if (plaintext_len > UINT16_MAX || HEADER_LEN + plaintext_len + TAG_LEN > capacity ||
        HEADER_LEN + plaintext_len + TAG_LEN > QUOTA_PACKET_MAX) {
        return false;
    }

    memcpy(packet, MAGIC, sizeof(MAGIC));
    packet[4] = VERSION;
    packet[5] = kind;
    memcpy(packet + 6, crypto->key_id, sizeof(crypto->key_id));
    esp_fill_random(packet + 14, 12);
    packet[26] = (uint8_t)(plaintext_len >> 8);
    packet[27] = (uint8_t)plaintext_len;

    size_t encrypted_len = 0;
    psa_status_t status = psa_aead_encrypt(
        (psa_key_id_t)crypto->psa_key_id, PSA_ALG_GCM, packet + 14, 12, packet, HEADER_LEN,
        (const uint8_t *)json, plaintext_len, packet + HEADER_LEN, capacity - HEADER_LEN,
        &encrypted_len);
    if (status != PSA_SUCCESS || encrypted_len != plaintext_len + TAG_LEN) return false;
    *packet_len = HEADER_LEN + encrypted_len;
    return true;
}

bool quota_packet_decode(quota_crypto_t *crypto, const uint8_t *packet, size_t packet_len,
                         quota_decoded_t *decoded) {
    if (!crypto->ready || packet_len < HEADER_LEN + TAG_LEN || packet_len > QUOTA_PACKET_MAX ||
        memcmp(packet, MAGIC, sizeof(MAGIC)) != 0 || packet[4] != VERSION ||
        packet[5] < QUOTA_KIND_SNAPSHOT || packet[5] > QUOTA_KIND_NO_SNAPSHOT ||
        memcmp(packet + 6, crypto->key_id, sizeof(crypto->key_id)) != 0) {
        return false;
    }
    size_t ciphertext_len = ((size_t)packet[26] << 8) | packet[27];
    if (HEADER_LEN + ciphertext_len + TAG_LEN != packet_len || ciphertext_len >= sizeof(decoded->json)) {
        return false;
    }

    size_t plaintext_len = 0;
    psa_status_t status = psa_aead_decrypt(
        (psa_key_id_t)crypto->psa_key_id, PSA_ALG_GCM, packet + 14, 12, packet, HEADER_LEN,
        packet + HEADER_LEN, ciphertext_len + TAG_LEN, (uint8_t *)decoded->json,
        sizeof(decoded->json) - 1, &plaintext_len);
    if (status != PSA_SUCCESS || plaintext_len != ciphertext_len) return false;
    decoded->json[plaintext_len] = '\0';
    decoded->json_len = plaintext_len;
    decoded->kind = packet[5];
    return true;
}
