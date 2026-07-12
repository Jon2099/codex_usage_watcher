#include "ssd1306.h"

#include <string.h>

#include "driver/i2c_master.h"
#include "esp_log.h"

#define OLED_WIDTH 128
#define OLED_HEIGHT 64
#define OLED_SDA GPIO_NUM_8
#define OLED_SCL GPIO_NUM_9

static const char *TAG = "oled";
static i2c_master_dev_handle_t device;
static uint8_t framebuffer[OLED_WIDTH * OLED_HEIGHT / 8];

static const uint8_t *glyph(char c) {
    static const uint8_t blank[5] = {0, 0, 0, 0, 0};
    static const uint8_t percent[5] = {0x63, 0x13, 0x08, 0x64, 0x63};
    static const uint8_t colon[5] = {0, 0x36, 0x36, 0, 0};
    static const uint8_t dash[5] = {0x08, 0x08, 0x08, 0x08, 0x08};
    static const uint8_t dot[5] = {0, 0x60, 0x60, 0, 0};
    static const uint8_t digits[10][5] = {
        {0x3E, 0x51, 0x49, 0x45, 0x3E}, {0x00, 0x42, 0x7F, 0x40, 0x00},
        {0x42, 0x61, 0x51, 0x49, 0x46}, {0x21, 0x41, 0x45, 0x4B, 0x31},
        {0x18, 0x14, 0x12, 0x7F, 0x10}, {0x27, 0x45, 0x45, 0x45, 0x39},
        {0x3C, 0x4A, 0x49, 0x49, 0x30}, {0x01, 0x71, 0x09, 0x05, 0x03},
        {0x36, 0x49, 0x49, 0x49, 0x36}, {0x06, 0x49, 0x49, 0x29, 0x1E},
    };
    static const uint8_t letters[26][5] = {
        {0x7E, 0x11, 0x11, 0x11, 0x7E}, {0x7F, 0x49, 0x49, 0x49, 0x36},
        {0x3E, 0x41, 0x41, 0x41, 0x22}, {0x7F, 0x41, 0x41, 0x22, 0x1C},
        {0x7F, 0x49, 0x49, 0x49, 0x41}, {0x7F, 0x09, 0x09, 0x09, 0x01},
        {0x3E, 0x41, 0x49, 0x49, 0x7A}, {0x7F, 0x08, 0x08, 0x08, 0x7F},
        {0x00, 0x41, 0x7F, 0x41, 0x00}, {0x20, 0x40, 0x41, 0x3F, 0x01},
        {0x7F, 0x08, 0x14, 0x22, 0x41}, {0x7F, 0x40, 0x40, 0x40, 0x40},
        {0x7F, 0x02, 0x0C, 0x02, 0x7F}, {0x7F, 0x04, 0x08, 0x10, 0x7F},
        {0x3E, 0x41, 0x41, 0x41, 0x3E}, {0x7F, 0x09, 0x09, 0x09, 0x06},
        {0x3E, 0x41, 0x51, 0x21, 0x5E}, {0x7F, 0x09, 0x19, 0x29, 0x46},
        {0x46, 0x49, 0x49, 0x49, 0x31}, {0x01, 0x01, 0x7F, 0x01, 0x01},
        {0x3F, 0x40, 0x40, 0x40, 0x3F}, {0x1F, 0x20, 0x40, 0x20, 0x1F},
        {0x3F, 0x40, 0x38, 0x40, 0x3F}, {0x63, 0x14, 0x08, 0x14, 0x63},
        {0x07, 0x08, 0x70, 0x08, 0x07}, {0x61, 0x51, 0x49, 0x45, 0x43},
    };
    if (c >= '0' && c <= '9') return digits[c - '0'];
    if (c >= 'a' && c <= 'z') c -= ('a' - 'A');
    if (c >= 'A' && c <= 'Z') return letters[c - 'A'];
    if (c == '%') return percent;
    if (c == ':') return colon;
    if (c == '-') return dash;
    if (c == '.') return dot;
    return blank;
}

static void pixel(int x, int y, bool on) {
    if (x < 0 || x >= OLED_WIDTH || y < 0 || y >= OLED_HEIGHT) return;
    uint8_t *value = &framebuffer[x + (y / 8) * OLED_WIDTH];
    uint8_t mask = 1u << (y % 8);
    if (on) *value |= mask;
    else *value &= (uint8_t)~mask;
}

static bool transmit(bool command, const uint8_t *data, size_t length) {
    uint8_t buffer[33];
    if (length > sizeof(buffer) - 1) return false;
    buffer[0] = command ? 0x00 : 0x40;
    memcpy(buffer + 1, data, length);
    esp_err_t error = i2c_master_transmit(device, buffer, length + 1, 100);
    if (error != ESP_OK) ESP_LOGE(TAG, "I2C transmit failed: %s", esp_err_to_name(error));
    return error == ESP_OK;
}

bool ssd1306_init(void) {
    i2c_master_bus_config_t bus_config = {
        .i2c_port = I2C_NUM_0,
        .sda_io_num = OLED_SDA,
        .scl_io_num = OLED_SCL,
        .clk_source = I2C_CLK_SRC_DEFAULT,
        .glitch_ignore_cnt = 7,
        .flags.enable_internal_pullup = true,
    };
    i2c_master_bus_handle_t bus;
    esp_err_t error = i2c_new_master_bus(&bus_config, &bus);
    if (error != ESP_OK) {
        ESP_LOGE(TAG, "I2C bus initialization failed: %s", esp_err_to_name(error));
        return false;
    }

    uint16_t address = 0;
    const uint16_t candidates[] = {0x3C, 0x3D};
    for (size_t index = 0; index < sizeof(candidates) / sizeof(candidates[0]); ++index) {
        if (i2c_master_probe(bus, candidates[index], 100) == ESP_OK) {
            address = candidates[index];
            break;
        }
    }
    if (address == 0) {
        ESP_LOGE(TAG, "no OLED ACK at 0x3c/0x3d on SDA=GPIO8 SCL=GPIO9; check power and wiring");
        return false;
    }

    i2c_device_config_t device_config = {
        .dev_addr_length = I2C_ADDR_BIT_LEN_7,
        .device_address = address,
        .scl_speed_hz = 100000,
    };
    error = i2c_master_bus_add_device(bus, &device_config, &device);
    if (error != ESP_OK) {
        ESP_LOGE(TAG, "failed to attach OLED at 0x%02x: %s", address, esp_err_to_name(error));
        return false;
    }

    const uint8_t init[] = {0xAE, 0xD5, 0x80, 0xA8, 0x3F, 0xD3, 0x00, 0x40,
                            0x8D, 0x14, 0x20, 0x00, 0xA1, 0xC8, 0xDA, 0x12,
                            0x81, 0xCF, 0xD9, 0xF1, 0xDB, 0x40, 0xA4, 0xA6, 0xAF};
    if (!transmit(true, init, sizeof(init))) return false;
    ssd1306_clear();
    ssd1306_present();
    ESP_LOGI(TAG, "SSD1306 ready: SDA=GPIO8 SCL=GPIO9 address=0x%02x", address);
    return true;
}

void ssd1306_clear(void) { memset(framebuffer, 0, sizeof(framebuffer)); }

void ssd1306_text(int x, int y, const char *text, int scale) {
    if (scale < 1) scale = 1;
    for (; *text != '\0'; ++text) {
        const uint8_t *columns = glyph(*text);
        for (int column = 0; column < 5; ++column) {
            for (int row = 0; row < 7; ++row) {
                if ((columns[column] & (1u << row)) == 0) continue;
                for (int dx = 0; dx < scale; ++dx) {
                    for (int dy = 0; dy < scale; ++dy) {
                        pixel(x + column * scale + dx, y + row * scale + dy, true);
                    }
                }
            }
        }
        x += 6 * scale;
    }
}

void ssd1306_rect(int x, int y, int width, int height, bool fill) {
    for (int dx = 0; dx < width; ++dx) {
        for (int dy = 0; dy < height; ++dy) {
            if (fill || dx == 0 || dy == 0 || dx == width - 1 || dy == height - 1) {
                pixel(x + dx, y + dy, true);
            }
        }
    }
}

void ssd1306_progress(int x, int y, int width, int percent) {
    if (percent < 0) percent = 0;
    if (percent > 100) percent = 100;
    ssd1306_rect(x, y, width, 5, false);
    int fill = (width - 2) * percent / 100;
    if (fill > 0) ssd1306_rect(x + 1, y + 1, fill, 3, true);
}

void ssd1306_present(void) {
    const uint8_t window[] = {0x21, 0, OLED_WIDTH - 1, 0x22, 0, 7};
    if (!transmit(true, window, sizeof(window))) return;
    for (size_t offset = 0; offset < sizeof(framebuffer); offset += 32) {
        transmit(false, framebuffer + offset, 32);
    }
}
