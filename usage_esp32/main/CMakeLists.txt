idf_component_register(
    SRCS "main.c" "quota_protocol.c" "ssd1306.c"
    INCLUDE_DIRS "."
    REQUIRES esp_wifi esp_event esp_netif esp_timer nvs_flash esp_driver_i2c mbedtls cjson lwip
)
