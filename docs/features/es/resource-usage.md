# Uso de recursos

El uso de memoria y CPU de Backglance depende principalmente de cuatro factores: si están activadas las capturas de pantalla, si está activado el OCR en segundo plano, si se está mostrando la ventana principal y qué plugins están activados.

Estos son los resultados de Backglance 0.14.1. Para versiones anteriores, consulta el [uso de recursos de versiones anteriores](./resource-usage-history.md).

- [Resultados en Windows](#resultados-en-windows)
- [Resultados en macOS](#resultados-en-macos)
- [Condiciones de la prueba](#condiciones-de-la-prueba)
- [Datos detallados](#datos-detallados)
  - [Datos de Windows](#datos-de-windows)
    - [Cada configuración](#cada-configuración)
    - [Por proceso](#por-proceso)
    - [Picos breves](#picos-breves)
  - [Datos de macOS](#datos-de-macos)
    - [Cada configuración](#cada-configuración-1)
    - [Por proceso](#por-proceso-1)
    - [Picos breves](#picos-breves-1)

## Resultados en Windows

| Ajustes | Ventana principal abierta | Ventana principal cerrada |
| --- | --- | --- |
| Capturas y OCR en segundo plano desactivados (predeterminado) | Unos 135 MB de memoria y 1,0% de CPU | Unos 27 MB de memoria y 0,6% de CPU |
| Solo capturas | Unos 135 MB de memoria y 1,3% de CPU | Unos 28 MB de memoria y 0,4% de CPU |
| Capturas y OCR en segundo plano | Unos 380 MB de memoria y 3,2% de CPU | Unos 280 MB de memoria y 2,2% de CPU |
| Plugin Focus | Unos 180 MB de memoria y 1,6% de CPU | Unos 145 MB de memoria y 0,6% de CPU |
| Plugin Focus con la isla | Unos 205 MB de memoria y 2,0% de CPU | Unos 175 MB de memoria y 0,7% de CPU |

> 1. Las cifras de memoria corresponden a la columna «Memoria» del Administrador de tareas: el conjunto de trabajo privado.
> 2. El uso de CPU es el promedio; 100% equivale a un núcleo a plena carga.
> 3. No se midió la potencia porque Windows no proporciona datos de consumo eléctrico por proceso.
> 4. El uso de GPU es prácticamente nulo: menos del 0,3% en total.
> 5. Al cerrar la ventana principal, la versión de Windows suspende los procesos web sin finalizarlos. Su uso de memoria baja de unos 116 MB a unos 8 MB en unos 30 segundos. Con el plugin Focus activado no baja; consulta [Por proceso](#por-proceso).
> 6. El plugin Focus se midió con las capturas y el OCR en segundo plano desactivados.

## Resultados en macOS

| Ajustes | Ventana principal abierta | Ventana principal cerrada |
| --- | --- | --- |
| Capturas y OCR en segundo plano desactivados (predeterminado) | Unos 195 MB de memoria, 3,0% de CPU y 4 mW de potencia | Unos 45 MB de memoria, 0,2% de CPU y menos de 1 mW de potencia |
| Solo capturas | Unos 180 MB de memoria, 3,0% de CPU y 8 mW de potencia | Unos 50 MB de memoria, 0,3% de CPU y 5 mW de potencia |
| Capturas y OCR en segundo plano | Unos 305 MB de memoria, 4,6% de CPU y 54 mW de potencia | Unos 145 MB de memoria, 1,6% de CPU y 43 mW de potencia |
| Plugin Focus | Unos 220 MB de memoria, 3,7% de CPU y 5 mW de potencia | Unos 90 MB de memoria, 1,0% de CPU y 2 mW de potencia |
| Plugin Focus con la isla | Unos 255 MB de memoria, 4,4% de CPU y 7 mW de potencia | Unos 135 MB de memoria, 1,3% de CPU y 2 mW de potencia |

> 1. Las cifras de memoria corresponden a la columna «Memoria» del Monitor de Actividad.
> 2. El uso de CPU es el promedio; 100% equivale a un núcleo a plena carga.
> 3. La potencia es el promedio estimado por proceso que muestra macOS. Sirve para comparar configuraciones, pero no equivale al consumo eléctrico real.
> 4. El uso de GPU es prácticamente nulo: menos del 0,2% en total.
> 5. Al cerrar la ventana principal, la versión de macOS finaliza el proceso web de la ventana principal. La memoria baja unos 60–90 segundos después. Con el plugin Focus activado, los procesos web del plugin siguen en marcha; consulta [Por proceso](#por-proceso-1).
> 6. El plugin Focus se midió con las capturas y el OCR en segundo plano desactivados.

## Condiciones de la prueba

- Windows: ordenador de sobremesa con AMD Ryzen 9 9950X3D, 64 GB de memoria, Windows 11 Pro, Backglance 0.14.1 y el plugin Focus 0.2.5. Durante la prueba se escribió texto automáticamente en el Bloc de notas y se alternó entre el Bloc de notas, el Explorador de archivos y la Calculadora.
- macOS: MacBook Air con Apple M5, 24 GB de memoria, macOS 27, conectado a la corriente, con Backglance 0.14.1 y el plugin Focus 0.2.5. Durante la prueba se escribió texto automáticamente en TextEdit y se alternó entre TextEdit, el Finder y la Calculadora.
- Se tomó una captura cada 30 segundos y también al cambiar de aplicación. Se cambió de aplicación cada 10–25 segundos.
- Cada configuración se ejecutó primero durante 90 segundos. Después se midió durante 3 minutos con la ventana principal abierta. Luego se cerró la ventana principal y, tras esperar 45 segundos, se midió durante otros 3 minutos.
- Se reinició Backglance antes de probar cada configuración. Tras mucho tiempo de uso continuo, la memoria puede superar los valores de la tabla.

Las cifras corresponden a los equipos y las condiciones de uso de estas pruebas; pueden variar en otros ordenadores. Cada configuración se midió una sola vez, así que las diferencias de unas décimas de punto en la CPU, y de 10–15 MB de memoria con la ventana principal abierta, son ruido. Los scripts de la prueba y los registros completos (en inglés): [Windows](https://github.com/Tomotsugu-dev/Backglance/blob/main/scripts/resource-bench/results/2026-12-20-windows-0.14.1.md), [macOS](https://github.com/Tomotsugu-dev/Backglance/blob/main/scripts/resource-bench/results/2026-12-21-macos-0.14.1.md).

## Datos detallados

### Datos de Windows

#### Cada configuración

| Ajustes | Ventana principal | Memoria promedio / máximo | CPU promedio / máximo | GPU | Capturas | OCR |
| --- | --- | --- | --- | --- | --- | --- |
| Capturas y OCR en segundo plano desactivados (predeterminado) | 🟠 Cerrada | 27 / 29 MB | 0,6% / 21% | 0 | 0 | 0 |
| Solo capturas | 🟠 Cerrada | 28 / 30 MB | 0,4% / 3% | 0 | 9 | 0 |
| Capturas y OCR en segundo plano | 🟠 Cerrada | 278 / 311 MB | 2,2% / 40% | 0,27% | 10 | 10 |
| Plugin Focus | 🟠 Cerrada | 146 / 149 MB | 0,6% / 6% | 0 | 0 | 0 |
| Plugin Focus con la isla | 🟠 Cerrada | 175 / 179 MB | 0,7% / 6% | 0 | 0 | 0 |
| Capturas y OCR en segundo plano desactivados (predeterminado) | 🟢 Abierta | 134 / 142 MB | 1,0% / 7% | 0,02% | 0 | 0 |
| Solo capturas | 🟢 Abierta | 134 / 138 MB | 1,3% / 9% | 0,01% | 10 | 0 |
| Capturas y OCR en segundo plano | 🟢 Abierta | 382 / 407 MB | 3,2% / 56% | 0,29% | 10 | 10 |
| Plugin Focus | 🟢 Abierta | 179 / 188 MB | 1,6% / 14% | 0,01% | 0 | 0 |
| Plugin Focus con la isla | 🟢 Abierta | 207 / 215 MB | 2,0% / 10% | 0,02% | 0 | 0 |

> 1. El máximo es la lectura más alta entre las muestras tomadas cada 2 segundos.
> 2. Las dos últimas columnas indican cuántas capturas se tomaron y cuántas se procesaron con OCR durante los 3 minutos de medición.

#### Por proceso

Memoria promedio de cada proceso con la ventana principal cerrada:

| Proceso | Capturas y OCR en segundo plano desactivados (predeterminado) | Plugin Focus | Plugin Focus con la isla |
| --- | --- | --- | --- |
| Proceso principal de Backglance | 19 MB | 19 MB | 22 MB |
| Procesos web de renderizado | 0,5 MB (1 proceso) | 50 MB (3 procesos) | 72 MB (4 procesos) |
| Proceso web de GPU | 2,4 MB | 35 MB | 37 MB |
| Proceso web del navegador | 2,4 MB | 30 MB | 32 MB |
| Procesos web de red, almacenamiento y otros | 3,1 MB | 12 MB | 12 MB |

> 1. Los procesos web pertenecen al componente WebView2 del sistema, que se encarga de mostrar la ventana principal y las páginas de los plugins. Con la ventana principal abierta, suman unos 116 MB.
> 2. Sin plugins, unos 30 segundos después de cerrar la ventana principal los procesos web bajan a unos 8 MB en total. Con el plugin Focus activado, se mantienen en unos 127 MB.
> 3. Activar el OCR en segundo plano añade unos 250 MB.

#### Picos breves

| Actividad | Pico de CPU |
| --- | --- |
| Tomar una captura de pantalla | Un 3% aprox. en total |
| Reconocer el texto de una captura | Un 40%–56% aprox. en total |

> 1. Los picos son promedios de 2 segundos. Los picos instantáneos pueden ser más altos y durar menos.
> 2. Esta vez, en Windows solo se registró el pico total de todos los procesos.

### Datos de macOS

#### Cada configuración

| Ajustes | Ventana principal | Memoria promedio / máximo | CPU promedio / máximo | GPU | Potencia | Capturas | OCR |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Capturas y OCR en segundo plano desactivados (predeterminado) | 🟠 Cerrada | 46 / 59 MB | 0,2% / 3% | 0 | 0,8 mW | 0 | 0 |
| Solo capturas | 🟠 Cerrada | 50 / 64 MB | 0,3% / 2% | 0 | 4,5 mW | 10 | 0 |
| Capturas y OCR en segundo plano | 🟠 Cerrada | 146 / 183 MB | 1,6% / 53% | 0 | 43 mW | 10 | 10 |
| Plugin Focus | 🟠 Cerrada | 88 / 103 MB | 1,0% / 7% | 0 | 1,7 mW | 0 | 0 |
| Plugin Focus con la isla | 🟠 Cerrada | 137 / 142 MB | 1,3% / 7% | 0 | 2,3 mW | 0 | 0 |
| Capturas y OCR en segundo plano desactivados (predeterminado) | 🟢 Abierta | 194 / 295 MB | 3,0% / 7% | 0,06% | 3,8 mW | 0 | 0 |
| Solo capturas | 🟢 Abierta | 180 / 284 MB | 3,0% / 8% | 0,07% | 8,2 mW | 10 | 0 |
| Capturas y OCR en segundo plano | 🟢 Abierta | 305 / 350 MB | 4,6% / 56% | 0,11% | 54 mW | 10 | 9 |
| Plugin Focus | 🟢 Abierta | 218 / 309 MB | 3,7% / 12% | 0,05% | 4,8 mW | 0 | 0 |
| Plugin Focus con la isla | 🟢 Abierta | 255 / 366 MB | 4,4% / 12% | 0,04% | 6,5 mW | 0 | 0 |

> 1. El máximo es la lectura más alta entre las muestras tomadas cada 2 segundos.
> 2. Las dos últimas columnas indican cuántas capturas se tomaron y cuántas se procesaron con OCR durante los 3 minutos de medición.

#### Por proceso

Memoria promedio de cada proceso con la ventana principal cerrada:

| Proceso | Capturas y OCR en segundo plano desactivados (predeterminado) | Plugin Focus | Plugin Focus con la isla |
| --- | --- | --- | --- |
| Proceso principal de Backglance | 40 MB | 43 MB | 44 MB |
| Procesos de contenido web | 0 (ningún proceso) | 26 MB (1 proceso) | 73 MB (2 procesos) |
| Proceso gráfico | 1,1 MB | 15 MB | 15 MB |
| Proceso de red | 4,2 MB | 4,5 MB | 4,6 MB |

> 1. Los tres últimos son procesos del sistema WebKit, que se encarga de mostrar la ventana principal y las páginas de los plugins. Con la ventana principal abierta, su proceso de contenido web usa unos 110–127 MB y el proceso gráfico unos 20 MB.
> 2. El plugin Focus añade un proceso de contenido web, y la isla añade otro más. Durante unos 7 minutos de medición, el proceso de la isla creció de 31 MB a 56 MB. En otra copia de Backglance que llevaba 19 horas en marcha, estos dos procesos usaban 40 MB y 67 MB, así que el crecimiento se detiene en algún momento. Esta prueba no encontró dónde.
> 3. Con el OCR en segundo plano activado, el proceso de reconocimiento de texto usa unos 94 MB con la ventana principal cerrada y unos 111 MB con ella abierta.

#### Picos breves

| Actividad | Pico de CPU |
| --- | --- |
| Tomar una captura de pantalla | Un 2%–3% aprox. en el proceso principal |
| Reconocer el texto de una captura | Un 53% aprox. en el proceso de reconocimiento de texto |
| Al activar el OCR en segundo plano, reconocer las 33 capturas acumuladas | 161%; terminó en unos 6 segundos |

> Los picos son promedios de 2 segundos. Los picos instantáneos pueden ser más altos y durar menos.
