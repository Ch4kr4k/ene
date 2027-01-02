/* PA5 on an STM32F407, without the vendor's headers. Built with:
 *   clang --target=thumbv7em-none-eabi -mcpu=cortex-m4 -Os -ffreestanding -ffunction-sections -c blinky.c
 *   ld.lld -z max-page-size=4 -T blinky.ld blinky.o -o blinky.elf
 */
#include <stdint.h>

#define RCC_AHB1ENR (*(volatile uint32_t *)0x40023830)
#define GPIOA_MODER (*(volatile uint32_t *)0x40020000)
#define GPIOA_ODR (*(volatile uint32_t *)0x40020014)

static uint32_t blinks;
static volatile uint32_t period = 100000;

void led_init(void) {
  RCC_AHB1ENR |= 1u << 0;
  GPIOA_MODER = (GPIOA_MODER & ~(3u << 10)) | (1u << 10);
}

void led_toggle(void) {
  GPIOA_ODR ^= 1u << 5;
  blinks++;
}

void Reset_Handler(void) {
  led_init();
  for (;;) {
    led_toggle();
    for (volatile uint32_t n = period; n > 0; n--) {
    }
  }
}

__attribute__((section(".isr_vector"), used)) static const void *const vectors[] = {
    (const void *)0x20020000, (const void *)Reset_Handler};
