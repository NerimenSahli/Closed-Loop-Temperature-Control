# Firmware notes

This document describes the implementation visible in `src/main.rs`.

## Execution model

- The main loop processes completed ADC sample pairs, updates TIM2 CCR1, reports serial status and sleeps with `WFI`.
- SysTick increments a millisecond counter.
- TIM10 update interrupt starts the first ADC conversion and toggles one of the four integrated LEDs.
- ADC interrupt reads the first conversion (LM35) and starts the second (potentiometer); after the second conversion it publishes the pair to the main loop.
- EXTI0 handles both button edges and accepts a press after at least 30 ms.
- TIM3 input-capture interrupt stores the interval between rising edges on PB4.

## Temperature calculations

The code calculates in Celsius regardless of the selected display unit:

`Tm = (LM35_raw * 165) >> 11`

`Tc = 50 + ((20 * POT_raw) >> 12)`

Fahrenheit conversion is applied only when printing:

`T_F = (T_C * 9) / 5 + 32`

## PWM control

The routine `reg_pid` uses `Kp = 800`, returns 200 when measured temperature is at or below target, and saturates at 16,000. Despite its name, this routine contains no integral or derivative state.

TIM2 is configured for PWM mode 1 on PA5 with `PSC = 1`, `ARR = 16000`, active-high output and an initial compare value of 200. With a 16 MHz timer clock, the counter clock is 8 MHz and the PWM frequency is approximately 500 Hz.

## Tachometer capture

TIM3 is configured with `PSC = 15`, giving a 1 MHz counter (1 µs per tick, assuming the APB1 timer clock is 16 MHz). The firmware captures rising-edge intervals and reports the period in microseconds. It does not calculate RPM.
