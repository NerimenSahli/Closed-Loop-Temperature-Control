
#![no_std]
#![no_main]

use core::cell::RefCell;
use core::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU16, AtomicU32, Ordering,
};

use cortex_m::interrupt::Mutex;
use cortex_m_rt::{entry, exception};
use panic_halt as _;
use stm32f4::stm32f411::{self as pac, interrupt, Interrupt};

// ============================================================
// SHARED VARIABLES
// ============================================================

// true = Celsius, false = Fahrenheit
static DEG_CK: AtomicBool = AtomicBool::new(true);

// LEDs PD12, PD13, PD14, PD15
static LED_INDEX: AtomicU8 = AtomicU8::new(0);

// GPIOD is shared by the main program and interrupt handlers.
static GPIOD: Mutex<RefCell<Option<pac::GPIOD>>> =
    Mutex::new(RefCell::new(None));

// ADC measurements
static LM35: AtomicU16 = AtomicU16::new(0);
static POT: AtomicU16 = AtomicU16::new(0);

// Set when both ADC conversions are complete.
static SEM: AtomicBool = AtomicBool::new(false);

// false = waiting for LM35
// true  = waiting for potentiometer
static ADC_PHASE: AtomicBool = AtomicBool::new(false);

// Millisecond counter
static SYSTEM_TICK: AtomicU32 = AtomicU32::new(0);

// Button debounce
static CANDIDATE: AtomicBool = AtomicBool::new(false);
static PRESS_TICK: AtomicU32 = AtomicU32::new(0);
static MODE_CHANGED: AtomicBool = AtomicBool::new(false);

// Fan tachometer measurement
static TACH_LAST_CAPTURE: AtomicU16 = AtomicU16::new(0);
static TACH_HAVE_CAPTURE: AtomicBool = AtomicBool::new(false);
static TACH_PERIOD_US: AtomicU16 = AtomicU16::new(0);
static TACH_VALID: AtomicBool = AtomicBool::new(false);

// UART reporting interval
static LAST_PRINT_TICK: AtomicU32 = AtomicU32::new(0);

// ============================================================
// MAIN
// ============================================================

#[entry]
fn main() -> ! {
    let dp = pac::Peripherals::take().unwrap();
    let cp = pac::CorePeripherals::take().unwrap();

    // --------------------------------------------------------
    // 1. CLOCK CONFIGURATION
    // HSI = 16 MHz, PLL disabled.
    // --------------------------------------------------------

    dp.RCC.cr.modify(|r, w| unsafe {
        w.bits(r.bits() | (1 << 0))
    });

    while dp.RCC.cr.read().bits() & (1 << 1) == 0 {}

    // Disable PLL.
    dp.RCC.cr.modify(|r, w| unsafe {
        w.bits(r.bits() & !(1 << 24))
    });

    while dp.RCC.cr.read().bits() & (1 << 25) != 0 {}

    // HSI selected as system clock.
    dp.RCC.cfgr.modify(|r, w| unsafe {
        w.bits(r.bits() & !0x0000_FCF3)
    });

    // Zero wait states for 16 MHz operation.
    dp.FLASH.acr.modify(|r, w| unsafe {
        w.bits(r.bits() & !0x7)
    });

    // --------------------------------------------------------
    // 2. SYSTICK: 1 ms INTERRUPT
    // --------------------------------------------------------

    let mut syst = cp.SYST;

    syst.set_clock_source(
        cortex_m::peripheral::syst::SystClkSource::Core,
    );
    syst.set_reload(16_000 - 1);
    syst.clear_current();
    syst.enable_interrupt();
    syst.enable_counter();

    // --------------------------------------------------------
    // 3. GPIO CLOCKS
    // GPIOA, GPIOB, GPIOD and SYSCFG
    // --------------------------------------------------------

    dp.RCC.ahb1enr.modify(|r, w| unsafe {
        w.bits(
            r.bits()
                | (1 << 0) // GPIOA
                | (1 << 1) // GPIOB
                | (1 << 3) // GPIOD
        )
    });

    dp.RCC.apb2enr.modify(|r, w| unsafe {
        w.bits(r.bits() | (1 << 14)) // SYSCFG
    });

    let _ = dp.RCC.ahb1enr.read().bits();
    let _ = dp.RCC.apb2enr.read().bits();

    // --------------------------------------------------------
    // 4. PA0: INTEGRATED USER BUTTON
    // Input mode, no pull-up or pull-down.
    // --------------------------------------------------------

    dp.GPIOA.moder.modify(|r, w| unsafe {
        w.bits(r.bits() & !(0b11 << 0))
    });

    dp.GPIOA.pupdr.modify(|r, w| unsafe {
        w.bits(r.bits() & !(0b11 << 0))
    });

    // --------------------------------------------------------
    // 5. PD5: INTEGRATED MODE INDICATOR
    // Open-drain output.
    // --------------------------------------------------------

    dp.GPIOD.moder.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !(0b11 << 10))
                | (0b01 << 10)
        )
    });

    dp.GPIOD.otyper.modify(|r, w| unsafe {
        w.bits(r.bits() | (1 << 5))
    });

    // Initially released: Celsius mode indicator OFF.
    dp.GPIOD.bsrr.write(|w| unsafe {
        w.bits(1 << 5)
    });

    // --------------------------------------------------------
    // 6. PD12-PD15: INTEGRATED LEDs
    // Push-pull outputs.
    // --------------------------------------------------------

    dp.GPIOD.moder.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !(0xFF << 24))
                | (0x55 << 24)
        )
    });

    dp.GPIOD.otyper.modify(|r, w| unsafe {
        w.bits(r.bits() & !(0xF << 12))
    });

    // Turn OFF all four LEDs initially.
    dp.GPIOD.bsrr.write(|w| unsafe {
        w.bits(0xF << 28)
    });

    // --------------------------------------------------------
    // 7. ENABLE TIM10 AND ADC1 CLOCKS
    // --------------------------------------------------------

    dp.RCC.apb2enr.modify(|r, w| unsafe {
        w.bits(
            r.bits()
                | (1 << 17) // TIM10
                | (1 << 8)  // ADC1
        )
    });

    // ADC clock = PCLK2 / 4 = 4 MHz.
    dp.ADC_COMMON.ccr.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !(0b11 << 16))
                | (0b01 << 16)
        )
    });

    // --------------------------------------------------------
    // 8. ADC GPIO CONFIGURATION
    //
    // PA1 = ADC1_IN1 = LM35
    // PB0 = ADC1_IN8 = potentiometer
    // --------------------------------------------------------

    // PA1 analog mode.
    dp.GPIOA.moder.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !(0b11 << 2))
                | (0b11 << 2)
        )
    });

    dp.GPIOA.pupdr.modify(|r, w| unsafe {
        w.bits(r.bits() & !(0b11 << 2))
    });

    // PB0 analog mode.
    dp.GPIOB.moder.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !0b11)
                | 0b11
        )
    });

    dp.GPIOB.pupdr.modify(|r, w| unsafe {
        w.bits(r.bits() & !0b11)
    });

    // --------------------------------------------------------
    // 9. ADC1 CONFIGURATION
    // Scan mode + discontinuous mode + EOC interrupt.
    // --------------------------------------------------------

    dp.ADC1.cr1.modify(|r, w| unsafe {
        w.bits(
            r.bits()
                | (1 << 8)  // SCAN
                | (1 << 11) // DISCEN
                | (1 << 5)  // EOCIE
        )
    });

    // Single conversion mode, right alignment,
    // software trigger, no external trigger.
    dp.ADC1.cr2.modify(|r, w| unsafe {
        w.bits(
            r.bits()
                & !(
                    (1 << 1)       // CONT = 0
                    | (1 << 10)    // EOCS initially 0
                    | (1 << 11)    // ALIGN = 0
                    | (0b11 << 28) // EXTEN = 00
                )
        )
    });

    // Sampling time = 15 cycles for channels 1 and 8.
    dp.ADC1.smpr2.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !((0b111 << 3) | (0b111 << 24)))
                | (0b001 << 3)
                | (0b001 << 24)
        )
    });

    // Two conversions in the regular sequence.
    // L = 2 - 1 = 1.
    dp.ADC1.sqr1.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !(0b1111 << 20))
                | (1 << 20)
        )
    });

    // First channel 1, then channel 8.
    dp.ADC1.sqr3.write(|w| unsafe {
        w.bits(1 | (8 << 5))
    });

    // EOC after each conversion; enable ADC.
    dp.ADC1.cr2.modify(|r, w| unsafe {
        w.bits(
            (r.bits()
                & !(
                    (1 << 1)
                    | (1 << 11)
                    | (0b11 << 28)
                ))
                | (1 << 10) // EOCS = 1
                | (1 << 0)  // ADON = 1
        )
    });

    // --------------------------------------------------------
    // 10. TIM10 CONFIGURATION
    //
    // PSC = 1600
    // ARR = 1000
    //
    // Update frequency:
    // 16 MHz / ((1600 + 1) * (1000 + 1))
    // approximately 9.984 Hz.
    //
    // TIM10 starts the ADC sequence and advances the LEDs.
    // --------------------------------------------------------

    dp.TIM10.psc.write(|w| unsafe {
        w.bits(1600)
    });

    dp.TIM10.arr.write(|w| unsafe {
        w.bits(1000)
    });

    dp.TIM10.egr.write(|w| unsafe {
        w.bits(1)
    });

    dp.TIM10.sr.write(|w| unsafe {
        w.bits(0)
    });

    dp.TIM10.dier.modify(|r, w| unsafe {
        w.bits(r.bits() | 1)
    });

    // --------------------------------------------------------
    // 11. ENABLE TIM2, TIM3 AND USART2 CLOCKS
    // --------------------------------------------------------

    dp.RCC.apb1enr.modify(|r, w| unsafe {
        w.bits(
            r.bits()
                | (1 << 0)  // TIM2
                | (1 << 1)  // TIM3
                | (1 << 17) // USART2
        )
    });

    let _ = dp.RCC.apb1enr.read().bits();

    // --------------------------------------------------------
    // 12. PA5: TIM2_CH1 PWM OUTPUT
    // Alternate function AF1.
    // --------------------------------------------------------

    dp.GPIOA.moder.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !(0b11 << 10))
                | (0b10 << 10)
        )
    });

    dp.GPIOA.otyper.modify(|r, w| unsafe {
        w.bits(r.bits() & !(1 << 5))
    });

    dp.GPIOA.pupdr.modify(|r, w| unsafe {
        w.bits(r.bits() & !(0b11 << 10))
    });

    dp.GPIOA.afrl.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !(0xF << 20))
                | (0b0001 << 20)
        )
    });

    // --------------------------------------------------------
    // 13. TIM2 PWM CONFIGURATION
    //
    // Original C++ parameters:
    // PSC = 1
    // ARR = 16000
    // PWM mode 1
    // Initial CCR1 = 200 (minimum command)
    //
    // PWM frequency approximately 499.97 Hz.
    // --------------------------------------------------------

    dp.TIM2.cr1.write(|w| unsafe {
        w.bits(0)
    });

    dp.TIM2.psc.write(|w| unsafe {
        w.bits(1)
    });

    dp.TIM2.arr.write(|w| unsafe {
        w.bits(16_000)
    });

    dp.TIM2.ccr1().write(|w| unsafe {
        w.bits(200)
    });

    // CH1: PWM mode 1, preload enabled.
    dp.TIM2.ccmr1_output().modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !((0b11 << 0) | (0b111 << 4) | (1 << 3)))
                | (0b110 << 4)
                | (1 << 3)
        )
    });

    // Enable channel 1, active-high polarity.
    dp.TIM2.ccer.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !((1 << 1) | (1 << 3)))
                | (1 << 0)
        )
    });

    // Enable ARR preload.
    dp.TIM2.cr1.modify(|r, w| unsafe {
        w.bits(r.bits() | (1 << 7))
    });

    dp.TIM2.egr.write(|w| unsafe {
        w.bits(1)
    });

    dp.TIM2.sr.write(|w| unsafe {
        w.bits(0)
    });

    // --------------------------------------------------------
    // 14. PB4: TIM3_CH1 FAN TACHOMETER INPUT
    // Alternate function AF2.
    // --------------------------------------------------------

    dp.GPIOB.moder.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !(0b11 << 8))
                | (0b10 << 8)
        )
    });

    // Configure PB4 as input-capture alternate function.
    dp.GPIOB.otyper.modify(|r, w| unsafe {
        w.bits(r.bits() & !(1 << 4))
    });

    // Enable pull-up on PB4.
    dp.GPIOB.pupdr.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !(0b11 << 8))
                | (0b01 << 8)
        )
    });

    dp.GPIOB.afrl.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !(0xF << 16))
                | (0b0010 << 16)
        )
    });

    // --------------------------------------------------------
    // 15. TIM3 INPUT CAPTURE CONFIGURATION
    //
    // Counter clock = 16 MHz / (15 + 1) = 1 MHz.
    // One counter tick = 1 microsecond.
    //
    // CH1 captures rising edges on TI1.
    // --------------------------------------------------------

    dp.TIM3.cr1.write(|w| unsafe {
        w.bits(0)
    });

    dp.TIM3.psc.write(|w| unsafe {
        w.bits(15)
    });

    dp.TIM3.arr.write(|w| unsafe {
        w.bits(0xFFFF)
    });

    // CC1S = 01: CC1 mapped to TI1.
    // Input filter = 0; input prescaler = DIV1.
    dp.TIM3.ccmr1_input().write(|w| unsafe {
        w.bits(0b01)
    });

    // Enable CH1 capture, rising edge.
    dp.TIM3.ccer.write(|w| unsafe {
        w.bits(1 << 0)
    });

    // Enable CC1 interrupt.
    dp.TIM3.dier.write(|w| unsafe {
        w.bits(1 << 1)
    });

    dp.TIM3.egr.write(|w| unsafe {
        w.bits(1)
    });

    dp.TIM3.sr.write(|w| unsafe {
        w.bits(0)
    });

    // --------------------------------------------------------
    // 16. USART2 CONFIGURATION
    //
    // PA2 = USART2_TX
    // PA3 = USART2_RX
    // Baud rate = 9600
    // PCLK1 = 16 MHz
    // --------------------------------------------------------

    dp.GPIOA.moder.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !((0b11 << 4) | (0b11 << 6)))
                | (0b10 << 4)
                | (0b10 << 6)
        )
    });

    dp.GPIOA.afrl.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !((0xF << 8) | (0xF << 12)))
                | (7 << 8)
                | (7 << 12)
        )
    });

    dp.GPIOA.pupdr.modify(|r, w| unsafe {
        w.bits(
            (r.bits() & !((0b11 << 4) | (0b11 << 6)))
                | (0b01 << 4)
                | (0b01 << 6)
        )
    });

    dp.USART2.brr.write(|w| unsafe {
        w.bits(1667)
    });

    // 1 stop bit.
    dp.USART2.cr2.modify(|r, w| unsafe {
        w.bits(r.bits() & !(0b11 << 12))
    });

    // Enable transmitter, receiver and USART.
    dp.USART2.cr1.modify(|r, w| unsafe {
        w.bits(
            r.bits()
                | (1 << 3)  // TE
                | (1 << 2)  // RE
                | (1 << 13) // UE
        )
    });

    // --------------------------------------------------------
    // 17. EXTI0 CONFIGURATION FOR PA0
    // Both rising and falling edges.
    // --------------------------------------------------------

    // EXTI0 mapped to GPIOA.
    dp.SYSCFG.exticr1.modify(|r, w| unsafe {
        w.bits(r.bits() & !0xF)
    });

    // Rising edge.
    dp.EXTI.rtsr.modify(|r, w| unsafe {
        w.bits(r.bits() | (1 << 0))
    });

    // Falling edge.
    dp.EXTI.ftsr.modify(|r, w| unsafe {
        w.bits(r.bits() | (1 << 0))
    });

    // Clear pending EXTI0 interrupt.
    dp.EXTI.pr.write(|w| unsafe {
        w.bits(1 << 0)
    });

    // Unmask EXTI0.
    dp.EXTI.imr.modify(|r, w| unsafe {
        w.bits(r.bits() | (1 << 0))
    });

    // --------------------------------------------------------
    // 18. STORE GPIOD FOR INTERRUPT HANDLERS
    // --------------------------------------------------------

    cortex_m::interrupt::free(|cs| {
        GPIOD.borrow(cs).replace(Some(dp.GPIOD));
    });

    // --------------------------------------------------------
    // 19. ENABLE NVIC INTERRUPTS
    // --------------------------------------------------------

    unsafe {
        let mut nvic = cp.NVIC;

        pac::NVIC::unpend(Interrupt::EXTI0);
        pac::NVIC::unpend(Interrupt::TIM1_UP_TIM10);
        pac::NVIC::unpend(Interrupt::ADC);
        pac::NVIC::unpend(Interrupt::TIM3);

        nvic.set_priority(Interrupt::EXTI0, 0);
        nvic.set_priority(Interrupt::TIM1_UP_TIM10, 0);
        nvic.set_priority(Interrupt::ADC, 1);
        nvic.set_priority(Interrupt::TIM3, 2);

        pac::NVIC::unmask(Interrupt::EXTI0);
        pac::NVIC::unmask(Interrupt::TIM1_UP_TIM10);
        pac::NVIC::unmask(Interrupt::ADC);
        pac::NVIC::unmask(Interrupt::TIM3);
    }

    // Start TIM3 and TIM2.
    dp.TIM3.cr1.modify(|r, w| unsafe {
        w.bits(r.bits() | 1)
    });

    dp.TIM2.cr1.modify(|r, w| unsafe {
        w.bits(r.bits() | 1)
    });

    // Start TIM10.
    dp.TIM10.cr1.modify(|r, w| unsafe {
        w.bits(r.bits() | 1)
    });

    uart_write_str(&dp.USART2, "\r\nTemperature control started\r\n");
    uart_write_str(&dp.USART2, "Mode: Celsius\r\n");

    // --------------------------------------------------------
    // 20. MAIN LOOP
    // --------------------------------------------------------

    loop {
        // Process a completed ADC pair.
        if SEM.swap(false, Ordering::Acquire) {
            let lm35_raw = LM35.load(Ordering::Relaxed) as u32;
            let pot_raw = POT.load(Ordering::Relaxed) as u32;

            // Original C++ temperature calculation:
            // Tm = (LM35 * 165) >> 11
            let tm = (lm35_raw * 165) >> 11;

            // Original C++ target calculation:
            // Tc = 50 + ((70 - 50) * POT >> 12)
            let tc = 50 + ((20 * pot_raw) >> 12);

            // Original C++ control function.
            let pwm = reg_pid(tm, tc);

            // Update TIM2 PWM compare register.
            dp.TIM2.ccr1().write(|w| unsafe {
                w.bits(pwm as u32)
            });

            // Keep the most recent control values available.
            let _ = (tm, tc);
        }

        // Print mode changes.
        if MODE_CHANGED.swap(false, Ordering::Acquire) {
            if DEG_CK.load(Ordering::Relaxed) {
                uart_write_str(&dp.USART2, "Mode: Celsius\r\n");
            } else {
                uart_write_str(&dp.USART2, "Mode: Fahrenheit\r\n");
            }
        }

        // Print measurements once per second.
        let now = SYSTEM_TICK.load(Ordering::Relaxed);
        let last = LAST_PRINT_TICK.load(Ordering::Relaxed);

        if now.wrapping_sub(last) >= 1000 {
            LAST_PRINT_TICK.store(now, Ordering::Relaxed);

            let lm35_raw = LM35.load(Ordering::Relaxed) as u32;
            let pot_raw = POT.load(Ordering::Relaxed) as u32;

            let tm_c = (lm35_raw * 165) >> 11;
            let tc_c = 50 + ((20 * pot_raw) >> 12);

            let pwm = reg_pid(tm_c, tc_c);

            let lm35_mv = (lm35_raw * 3300) / 4095;
            let pot_mv = (pot_raw * 3300) / 4095;

            uart_write_str(&dp.USART2, "\r\nLM35 raw: ");
            uart_write_u32(&dp.USART2, lm35_raw);

            uart_write_str(&dp.USART2, "  Voltage: ");
            uart_write_u32(&dp.USART2, lm35_mv);
            uart_write_str(&dp.USART2, " mV\r\n");

            uart_write_str(&dp.USART2, "Pot raw: ");
            uart_write_u32(&dp.USART2, pot_raw);

            uart_write_str(&dp.USART2, "  Voltage: ");
            uart_write_u32(&dp.USART2, pot_mv);
            uart_write_str(&dp.USART2, " mV\r\n");

            uart_write_str(&dp.USART2, "Temperature: ");
            uart_write_u32(&dp.USART2, tm_c);

            if DEG_CK.load(Ordering::Relaxed) {
                uart_write_str(&dp.USART2, " C\r\n");
            } else {
                let tm_f = (tm_c * 9) / 5 + 32;
                uart_write_u32(&dp.USART2, tm_f);
                uart_write_str(&dp.USART2, " F\r\n");
            }

            uart_write_str(&dp.USART2, "Target: ");
            if DEG_CK.load(Ordering::Relaxed) {
                uart_write_u32(&dp.USART2, tc_c);
                uart_write_str(&dp.USART2, " C\r\n");
            } else {
                let tc_f = (tc_c * 9) / 5 + 32;
                uart_write_u32(&dp.USART2, tc_f);
                uart_write_str(&dp.USART2, " F\r\n");
            }

            uart_write_str(&dp.USART2, "PWM compare: ");
            uart_write_u32(&dp.USART2, pwm as u32);
            uart_write_str(&dp.USART2, "\r\n");

            // Fan tachometer period.
            if TACH_VALID.load(Ordering::Acquire) {
                let period = TACH_PERIOD_US.load(Ordering::Relaxed);

                uart_write_str(&dp.USART2, "Fan tach period: ");
                uart_write_u32(&dp.USART2, period as u32);
                uart_write_str(&dp.USART2, " us\r\n");
            } else {
                uart_write_str(&dp.USART2, "Fan tach: waiting for pulses\r\n");
            }
        }

        cortex_m::asm::wfi();
    }
}

// ============================================================
// SYSTICK INTERRUPT
// Runs every 1 ms.
// ============================================================

#[exception]
fn SysTick() {
    SYSTEM_TICK.fetch_add(1, Ordering::Relaxed);
}

// ============================================================
// EXTI0 INTERRUPT: PA0 USER BUTTON
// ============================================================

#[interrupt]
fn EXTI0() {
    let gpioa = unsafe { &*pac::GPIOA::ptr() };

    // User button is active high.
    let button_pressed =
        gpioa.idr.read().bits() & (1 << 0) != 0;

    let now = SYSTEM_TICK.load(Ordering::Relaxed);

    if button_pressed {
        // Rising edge: button pressed.
        PRESS_TICK.store(now, Ordering::Relaxed);
        CANDIDATE.store(true, Ordering::Relaxed);
    } else {
        // Falling edge: button released.
        if CANDIDATE.swap(false, Ordering::Relaxed) {
            let press_time = PRESS_TICK.load(Ordering::Relaxed);
            let elapsed = now.wrapping_sub(press_time);

            // Accept a press lasting at least 30 ms.
            if elapsed >= 30 {
                // Toggle Celsius/Fahrenheit.
                let old_mode =
                    DEG_CK.fetch_xor(true, Ordering::Relaxed);

                let new_mode_is_celsius = !old_mode;

                // Update integrated PD5 indicator.
                cortex_m::interrupt::free(|cs| {
                    if let Some(gpiod) =
                        GPIOD.borrow(cs).borrow().as_ref()
                    {
                        if new_mode_is_celsius {
                            // Celsius: release open-drain output.
                            gpiod.bsrr.write(|w| unsafe {
                                w.bits(1 << 5)
                            });
                        } else {
                            // Fahrenheit: pull output LOW.
                            gpiod.bsrr.write(|w| unsafe {
                                w.bits(1 << 21)
                            });
                        }
                    }
                });

                MODE_CHANGED.store(true, Ordering::Release);
            }
        }
    }

    // Clear EXTI0 pending flag.
    unsafe {
        (*pac::EXTI::ptr())
            .pr
            .write(|w| w.bits(1 << 0));
    }
}

// ============================================================
// TIM10 INTERRUPT
// Starts ADC conversion and advances the LED sequence.
// ============================================================

#[interrupt]
fn TIM1_UP_TIM10() {
    let tim10 = unsafe { &*pac::TIM10::ptr() };

    if tim10.sr.read().bits() & 1 != 0 {
        // Clear update flag.
        tim10.sr.write(|w| unsafe {
            w.bits(0)
        });

        // Start first ADC conversion: channel 1, LM35.
        let adc = unsafe { &*pac::ADC1::ptr() };

        adc.cr2.modify(|r, w| unsafe {
            w.bits(r.bits() | (1 << 30))
        });

        // Select LED index 0, 1, 2 or 3.
        let index =
            LED_INDEX.fetch_add(1, Ordering::Relaxed) % 4;

        let pin = 12 + index as u32;

        // Toggle the selected integrated LED.
        cortex_m::interrupt::free(|cs| {
            if let Some(gpiod) =
                GPIOD.borrow(cs).borrow().as_ref()
            {
                gpiod.odr.modify(|r, w| unsafe {
                    w.bits(r.bits() ^ (1 << pin))
                });
            }
        });
    }
}

// ============================================================
// ADC INTERRUPT
// Reads LM35 first, then the potentiometer.
// ============================================================

#[interrupt]
fn ADC() {
    let adc = unsafe { &*pac::ADC1::ptr() };

    // Check EOC flag.
    if adc.sr.read().bits() & (1 << 1) != 0 {
        // Reading DR retrieves the result and clears EOC.
        let value = adc.dr.read().bits() as u16;

        if !ADC_PHASE.swap(true, Ordering::Relaxed) {
            // First conversion: LM35 on PA1.
            LM35.store(value, Ordering::Relaxed);

            // Start second conversion: potentiometer on PB0.
            adc.cr2.modify(|r, w| unsafe {
                w.bits(r.bits() | (1 << 30))
            });
        } else {
            // Second conversion: potentiometer.
            POT.store(value, Ordering::Relaxed);

            // Prepare for next pair.
            ADC_PHASE.store(false, Ordering::Relaxed);

            // Both measurements are ready.
            SEM.store(true, Ordering::Release);
        }
    }
}

// ============================================================
// TIM3 INTERRUPT: FAN TACHOMETER
//
// TIM3 counter runs at 1 MHz.
// Each tick corresponds to 1 microsecond.
//
// The first rising edge is only a reference.
// The second rising edge gives the first valid period.
// ============================================================

#[interrupt]
fn TIM3() {
    let tim3 = unsafe { &*pac::TIM3::ptr() };

    let status = tim3.sr.read().bits();

    // CC1IF: input capture channel 1.
    if status & (1 << 1) != 0 {
        // Reading CCR1 obtains the captured counter value
        // and clears the capture flag.
        let capture = tim3.ccr1().read().bits() as u16;

        if TACH_HAVE_CAPTURE.swap(true, Ordering::Relaxed) {
            let previous =
                TACH_LAST_CAPTURE.load(Ordering::Relaxed);

            // Wrapping subtraction handles one 16-bit counter wrap.
            let period = capture.wrapping_sub(previous);

            if period != 0 {
                TACH_PERIOD_US.store(period, Ordering::Relaxed);
                TACH_VALID.store(true, Ordering::Release);
            }
        }

        TACH_LAST_CAPTURE.store(capture, Ordering::Relaxed);
    }
}

// ============================================================
// PID-LIKE CONTROL FUNCTION
// Preserves the original C++ implementation.
// ============================================================

fn reg_pid(tm: u32, tc: u32) -> u16 {
    const KP: u32 = 800;
    const PWM_MIN: u32 = 200;
    const PWM_MAX: u32 = 16_000;

    if tm <= tc {
        return PWM_MIN as u16;
    }

    let result = (tm - tc) * KP;

    if result > PWM_MAX {
        return PWM_MAX as u16;
    }

    result as u16
}

// ============================================================
// USART2 HELPERS
// ============================================================

fn uart_write_byte(usart: &pac::USART2, byte: u8) {
    // Wait until transmit data register is empty.
    while usart.sr.read().bits() & (1 << 7) == 0 {}

    usart.dr.write(|w| unsafe {
        w.bits(byte as u32)
    });
}

fn uart_write_str(usart: &pac::USART2, message: &str) {
    for byte in message.bytes() {
        uart_write_byte(usart, byte);
    }
}

fn uart_write_u32(usart: &pac::USART2, mut value: u32) {
    let mut buffer = [0u8; 10];
    let mut index = buffer.len();

    if value == 0 {
        uart_write_byte(usart, b'0');
        return;
    }

    while value > 0 {
        index -= 1;
        buffer[index] = b'0' + (value % 10) as u8;
        value /= 10;
    }

    for byte in &buffer[index..] {
        uart_write_byte(usart, *byte);
    }
}
