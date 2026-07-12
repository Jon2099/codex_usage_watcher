#pragma once

#include <stdbool.h>
#include <stdint.h>

bool ssd1306_init(void);
void ssd1306_clear(void);
void ssd1306_text(int x, int y, const char *text, int scale);
void ssd1306_rect(int x, int y, int width, int height, bool fill);
void ssd1306_progress(int x, int y, int width, int percent);
void ssd1306_present(void);
