# Hardware pinout

## Integrated STM32F411E-Discovery connections

| Pin | Use | Board connection |
|---|---|---|
| PA0 | EXTI0 user button | Integrated user button |
| PD5 | Mode indicator, open-drain | Board-integrated indicator |
| PD12 | LED status | LD4 green |
| PD13 | LED status | LD3 orange |
| PD14 | LED status | LD5 red |
| PD15 | LED status | LD6 blue |

These pins are already on the development board; no external button or LEDs are required.

## Maquette / external connections

| Pin | Peripheral | Role |
|---|---|---|
| PA1 | ADC1_IN1 | LM35 output |
| PB0 | ADC1_IN8 | Potentiometer wiper |
| PA5 | TIM2_CH1 | PWM signal to fan driver |
| PB4 | TIM3_CH1 | Fan tachometer input |
| PA2 | USART2_TX | Serial adapter RX |
| PA3 | USART2_RX | Serial adapter TX |
| GND | — | Shared ground |

Use a suitable external fan supply and driver. Do not connect the fan motor directly to PA5 or another GPIO. Keep STM32 ADC inputs within their permitted voltage range.
