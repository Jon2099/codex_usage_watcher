#include <errno.h>
#include <inttypes.h>
#include <math.h>
#include <stdio.h>
#include <string.h>
#include <time.h>

#include "cJSON.h"
#include "esp_event.h"
#include "esp_log.h"
#include "esp_netif.h"
#include "esp_random.h"
#include "esp_sntp.h"
#include "esp_timer.h"
#include "esp_wifi.h"
#include "freertos/FreeRTOS.h"
#include "freertos/event_groups.h"
#include "freertos/semphr.h"
#include "freertos/task.h"
#include "lwip/inet.h"
#include "lwip/sockets.h"
#include "nvs_flash.h"

#include "quota_protocol.h"
#include "secrets.h"
#include "ssd1306.h"

#define WIFI_CONNECTED_BIT BIT0
#define SNAPSHOT_TIMEOUT_MS 30000ULL
#define STALE_AFTER_MS 90000ULL
#define OFFLINE_AFTER_MS 300000ULL

static const char *TAG = "usage_esp32";
static EventGroupHandle_t wifi_events;
static SemaphoreHandle_t model_mutex;
static esp_netif_t *station_netif;
static quota_crypto_t crypto;
static bool app_key_valid;

typedef struct {
    bool wifi_connected;
    bool has_snapshot;
    bool desktop_stale;
    char ip[16];
    float h5_remaining;
    int64_t h5_reset;
    float week_remaining;
    int64_t week_reset;
    uint64_t last_snapshot_ms;
} display_model_t;

static display_model_t model;

static uint64_t now_ms(void) { return (uint64_t)(esp_timer_get_time() / 1000); }

static void start_sntp_once(void) {
    static bool started;
    if (started) return;
    esp_sntp_setoperatingmode(SNTP_OPMODE_POLL);
    esp_sntp_setservername(0, "pool.ntp.org");
    esp_sntp_init();
    started = true;
}

static void wifi_event_handler(void *arg, esp_event_base_t base, int32_t event_id, void *data) {
    (void)arg;
    if (base == WIFI_EVENT && event_id == WIFI_EVENT_STA_START) {
        esp_wifi_connect();
    } else if (base == WIFI_EVENT && event_id == WIFI_EVENT_STA_DISCONNECTED) {
        xEventGroupClearBits(wifi_events, WIFI_CONNECTED_BIT);
        xSemaphoreTake(model_mutex, portMAX_DELAY);
        model.wifi_connected = false;
        xSemaphoreGive(model_mutex);
        esp_wifi_connect();
    } else if (base == IP_EVENT && event_id == IP_EVENT_STA_GOT_IP) {
        ip_event_got_ip_t *event = (ip_event_got_ip_t *)data;
        xSemaphoreTake(model_mutex, portMAX_DELAY);
        model.wifi_connected = true;
        snprintf(model.ip, sizeof(model.ip), IPSTR, IP2STR(&event->ip_info.ip));
        xSemaphoreGive(model_mutex);
        xEventGroupSetBits(wifi_events, WIFI_CONNECTED_BIT);
        start_sntp_once();
        ESP_LOGI(TAG, "Wi-Fi connected: " IPSTR, IP2STR(&event->ip_info.ip));
    }
}

static void wifi_init(void) {
    ESP_ERROR_CHECK(esp_netif_init());
    ESP_ERROR_CHECK(esp_event_loop_create_default());
    station_netif = esp_netif_create_default_wifi_sta();
    wifi_init_config_t init = WIFI_INIT_CONFIG_DEFAULT();
    ESP_ERROR_CHECK(esp_wifi_init(&init));
    ESP_ERROR_CHECK(esp_event_handler_register(WIFI_EVENT, ESP_EVENT_ANY_ID, wifi_event_handler, NULL));
    ESP_ERROR_CHECK(esp_event_handler_register(IP_EVENT, IP_EVENT_STA_GOT_IP, wifi_event_handler, NULL));

    wifi_config_t config = {0};
    strlcpy((char *)config.sta.ssid, WIFI_SSID, sizeof(config.sta.ssid));
    strlcpy((char *)config.sta.password, WIFI_PASSWORD, sizeof(config.sta.password));
    config.sta.threshold.authmode = WIFI_AUTH_WPA2_PSK;
    config.sta.pmf_cfg.capable = true;
    config.sta.pmf_cfg.required = false;
    ESP_ERROR_CHECK(esp_wifi_set_mode(WIFI_MODE_STA));
    ESP_ERROR_CHECK(esp_wifi_set_config(WIFI_IF_STA, &config));
    ESP_ERROR_CHECK(esp_wifi_set_ps(WIFI_PS_MIN_MODEM));
    ESP_ERROR_CHECK(esp_wifi_start());
}

static bool nonce_seen_or_store(const uint8_t nonce[12]) {
    static uint8_t recent[8][12];
    static size_t count;
    static size_t cursor;
    for (size_t i = 0; i < count; ++i) {
        if (memcmp(recent[i], nonce, 12) == 0) return true;
    }
    memcpy(recent[cursor], nonce, 12);
    cursor = (cursor + 1) % 8;
    if (count < 8) ++count;
    return false;
}

static bool json_number(cJSON *object, const char *name, double *value) {
    cJSON *item = cJSON_GetObjectItemCaseSensitive(object, name);
    if (!cJSON_IsNumber(item) || !isfinite(item->valuedouble)) return false;
    *value = item->valuedouble;
    return true;
}

static bool accept_snapshot(const quota_decoded_t *packet, uint64_t pending_rid,
                            bool *matched_reply) {
    static uint32_t desktop_sid;
    static uint64_t desktop_seq;
    cJSON *root = cJSON_ParseWithLength(packet->json, packet->json_len);
    if (root == NULL) return false;

    double sid_value, seq_value, h5_remain, h5_reset, week_remain, week_reset;
    cJSON *h5 = cJSON_GetObjectItemCaseSensitive(root, "h5");
    cJSON *week = cJSON_GetObjectItemCaseSensitive(root, "week");
    bool valid = json_number(root, "sid", &sid_value) && json_number(root, "seq", &seq_value) &&
                 cJSON_IsObject(h5) && cJSON_IsObject(week) &&
                 json_number(h5, "remain", &h5_remain) && json_number(h5, "reset", &h5_reset) &&
                 json_number(week, "remain", &week_remain) &&
                 json_number(week, "reset", &week_reset) && h5_remain >= 0 && h5_remain <= 100 &&
                 week_remain >= 0 && week_remain <= 100 && h5_reset >= 0 && week_reset >= 0;
    uint32_t sid = (uint32_t)sid_value;
    uint64_t seq = (uint64_t)seq_value;
    if (valid && sid == desktop_sid && seq <= desktop_seq) valid = false;
    if (!valid) {
        cJSON_Delete(root);
        return false;
    }
    desktop_sid = sid;
    desktop_seq = seq;

    cJSON *reply = cJSON_GetObjectItemCaseSensitive(root, "reply");
    *matched_reply = cJSON_IsNumber(reply) && (uint64_t)reply->valuedouble == pending_rid;
    cJSON *stale = cJSON_GetObjectItemCaseSensitive(root, "stale");
    xSemaphoreTake(model_mutex, portMAX_DELAY);
    model.has_snapshot = true;
    model.desktop_stale = cJSON_IsTrue(stale);
    model.h5_remaining = (float)h5_remain;
    model.h5_reset = (int64_t)h5_reset;
    model.week_remaining = (float)week_remain;
    model.week_reset = (int64_t)week_reset;
    model.last_snapshot_ms = now_ms();
    xSemaphoreGive(model_mutex);
    cJSON_Delete(root);
    return true;
}

static bool no_snapshot_matches(const quota_decoded_t *packet, uint64_t rid, uint32_t *retry_after) {
    cJSON *root = cJSON_ParseWithLength(packet->json, packet->json_len);
    if (root == NULL) return false;
    double reply, retry;
    bool valid = json_number(root, "reply", &reply) && json_number(root, "retry_after", &retry) &&
                 (uint64_t)reply == rid && retry >= 1 && retry <= 30;
    if (valid) *retry_after = (uint32_t)retry;
    cJSON_Delete(root);
    return valid;
}

static bool send_snapshot_request(int socket_fd, uint32_t sid, uint64_t seq, uint64_t rid) {
    esp_netif_ip_info_t info;
    if (esp_netif_get_ip_info(station_netif, &info) != ESP_OK || info.ip.addr == 0) return false;
    char json[160];
    time_t current_time = time(NULL);
    int length = snprintf(json, sizeof(json),
                          "{\"sid\":%" PRIu32 ",\"seq\":%" PRIu64
                          ",\"rid\":%" PRIu64 ",\"sent\":%lld}",
                          sid, seq, rid, (long long)current_time);
    if (length <= 0 || (size_t)length >= sizeof(json)) return false;
    uint8_t packet[QUOTA_PACKET_MAX];
    size_t packet_len;
    if (!quota_packet_encode(&crypto, QUOTA_KIND_REQUEST, json, packet, sizeof(packet), &packet_len)) {
        return false;
    }
    struct sockaddr_in target = {
        .sin_family = AF_INET,
        .sin_port = htons(QUOTA_UDP_PORT),
        .sin_addr.s_addr = info.ip.addr | ~info.netmask.addr,
    };
    return sendto(socket_fd, packet, packet_len, 0, (struct sockaddr *)&target, sizeof(target)) ==
           (ssize_t)packet_len;
}

static void udp_task(void *arg) {
    (void)arg;
    int socket_fd = socket(AF_INET, SOCK_DGRAM, IPPROTO_IP);
    if (socket_fd < 0) {
        ESP_LOGE(TAG, "UDP socket failed: %d", errno);
        vTaskDelete(NULL);
        return;
    }
    int enabled = 1;
    setsockopt(socket_fd, SOL_SOCKET, SO_BROADCAST, &enabled, sizeof(enabled));
    setsockopt(socket_fd, SOL_SOCKET, SO_REUSEADDR, &enabled, sizeof(enabled));
    struct timeval timeout = {.tv_sec = 0, .tv_usec = 200000};
    setsockopt(socket_fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout));
    struct sockaddr_in local = {
        .sin_family = AF_INET,
        .sin_port = htons(QUOTA_UDP_PORT),
        .sin_addr.s_addr = htonl(INADDR_ANY),
    };
    if (bind(socket_fd, (struct sockaddr *)&local, sizeof(local)) != 0) {
        ESP_LOGE(TAG, "UDP bind failed: %d", errno);
        close(socket_fd);
        vTaskDelete(NULL);
        return;
    }

    uint32_t request_sid = esp_random();
    uint64_t request_seq = 0;
    uint64_t pending_rid = 0;
    bool pending = false;
    uint32_t retry_ms = 3000;
    uint64_t next_request = now_ms() + SNAPSHOT_TIMEOUT_MS;
    uint8_t packet[QUOTA_PACKET_MAX + 1];
    ESP_LOGI(TAG, "encrypted UDP listener ready on port %d", QUOTA_UDP_PORT);

    while (true) {
        EventBits_t connected = xEventGroupGetBits(wifi_events) & WIFI_CONNECTED_BIT;
        if (!connected) {
            pending = false;
            retry_ms = 3000;
            next_request = now_ms() + SNAPSHOT_TIMEOUT_MS;
            vTaskDelay(pdMS_TO_TICKS(250));
            continue;
        }

        struct sockaddr_storage source;
        socklen_t source_len = sizeof(source);
        ssize_t received = recvfrom(socket_fd, packet, sizeof(packet), 0,
                                    (struct sockaddr *)&source, &source_len);
        if (received > 0 && received <= QUOTA_PACKET_MAX) {
            quota_decoded_t decoded;
            if (quota_packet_decode(&crypto, packet, (size_t)received, &decoded) &&
                !nonce_seen_or_store(packet + 14)) {
                if (decoded.kind == QUOTA_KIND_SNAPSHOT) {
                    bool matched = false;
                    if (accept_snapshot(&decoded, pending_rid, &matched)) {
                        pending = false;
                        retry_ms = 3000;
                        next_request = now_ms() + SNAPSHOT_TIMEOUT_MS;
                        ESP_LOGI(TAG, "quota snapshot received%s", matched ? " (requested)" : "");
                    }
                } else if (decoded.kind == QUOTA_KIND_NO_SNAPSHOT && pending) {
                    uint32_t retry_after;
                    if (no_snapshot_matches(&decoded, pending_rid, &retry_after)) {
                        pending = false;
                        next_request = now_ms() + retry_after * 1000ULL;
                    }
                }
            }
        }

        uint64_t current = now_ms();
        if (current >= next_request) {
            pending_rid = ((uint64_t)esp_random() << 32) | esp_random();
            ++request_seq;
            if (send_snapshot_request(socket_fd, request_sid, request_seq, pending_rid)) {
                ESP_LOGI(TAG, "snapshot request sent, retry in %u ms", retry_ms);
            }
            pending = true;
            uint32_t jitter = esp_random() % 501;
            next_request = current + retry_ms + jitter;
            if (retry_ms < 30000) retry_ms = retry_ms >= 12000 ? 30000 : retry_ms * 2;
        }
    }
}

static void countdown(char output[10], int64_t reset) {
    time_t current = time(NULL);
    if (current < 1700000000 || reset <= current) {
        strlcpy(output, "--", 10);
        return;
    }
    int64_t seconds = reset - current;
    int64_t days = seconds / 86400;
    int hours = (int)((seconds % 86400) / 3600);
    int minutes = (int)((seconds % 3600) / 60);
    if (days > 999) strlcpy(output, "999D+", 10);
    else if (days > 0) snprintf(output, 10, "%lldD%dH", (long long)days, hours);
    else if (hours > 0) snprintf(output, 10, "%dH%dM", hours, minutes);
    else snprintf(output, 10, "%dM", minutes);
}

static void display_task(void *arg) {
    (void)arg;
    if (!ssd1306_init()) {
        ESP_LOGE(TAG, "OLED initialization failed");
        vTaskDelete(NULL);
        return;
    }
    while (true) {
        display_model_t current;
        xSemaphoreTake(model_mutex, portMAX_DELAY);
        current = model;
        xSemaphoreGive(model_mutex);
        ssd1306_clear();
        // Yellow/blue SSD1306 panels have a fixed physical color split at row 16.
        // Keep the header in the yellow band and all quota content in the blue band.
        if (!app_key_valid) {
            ssd1306_text(0, 4, "CODEX", 1);
            ssd1306_text(31, 27, "BAD APP KEY", 1);
        } else if (!current.wifi_connected) {
            ssd1306_text(0, 4, "CODEX", 1);
            ssd1306_text(28, 27, "CONNECT WIFI", 1);
        } else if (!current.has_snapshot) {
            ssd1306_text(0, 4, "CODEX", 1);
            ssd1306_text(40, 24, "WAIT UDP", 1);
            ssd1306_text(18, 42, current.ip, 1);
        } else {
            uint64_t age = now_ms() - current.last_snapshot_ms;
            if (age >= OFFLINE_AFTER_MS) {
                ssd1306_text(0, 4, "CODEX", 1);
                ssd1306_text(43, 24, "DESKTOP", 1);
                ssd1306_text(43, 42, "OFFLINE", 1);
            } else {
                ssd1306_text(0, 4, "CODEX", 1);
                if (current.desktop_stale || age >= STALE_AFTER_MS) {
                    ssd1306_text(92, 4, "STALE", 1);
                } else {
                    ssd1306_rect(121, 5, 5, 5, true);
                }
                char percent[8], remaining[10];
                snprintf(percent, sizeof(percent), "%.0f%%", current.h5_remaining);
                countdown(remaining, current.h5_reset);
                ssd1306_text(0, 20, "5H", 1);
                ssd1306_text(25, 16, percent, 2);
                ssd1306_text(88, 20, remaining, 1);
                ssd1306_progress(0, 31, 128, (int)lroundf(current.h5_remaining));

                snprintf(percent, sizeof(percent), "%.0f%%", current.week_remaining);
                countdown(remaining, current.week_reset);
                ssd1306_text(0, 45, "WK", 1);
                ssd1306_text(25, 41, percent, 2);
                ssd1306_text(88, 45, remaining, 1);
                ssd1306_progress(0, 59, 128, (int)lroundf(current.week_remaining));
            }
        }
        ssd1306_present();
        vTaskDelay(pdMS_TO_TICKS(1000));
    }
}

void app_main(void) {
    esp_err_t nvs = nvs_flash_init();
    if (nvs == ESP_ERR_NVS_NO_FREE_PAGES || nvs == ESP_ERR_NVS_NEW_VERSION_FOUND) {
        ESP_ERROR_CHECK(nvs_flash_erase());
        ESP_ERROR_CHECK(nvs_flash_init());
    } else {
        ESP_ERROR_CHECK(nvs);
    }
    wifi_events = xEventGroupCreate();
    model_mutex = xSemaphoreCreateMutex();
    app_key_valid = quota_crypto_init(&crypto, APP_KEY_BASE64URL);
    if (!app_key_valid) ESP_LOGE(TAG, "APP_KEY_BASE64URL must decode to exactly 32 bytes");
    wifi_init();
    xTaskCreate(display_task, "display", 4096, NULL, 4, NULL);
    if (app_key_valid) xTaskCreate(udp_task, "quota_udp", 6144, NULL, 5, NULL);
}
