# Uso de recursos

O uso de memória e CPU do Backglance depende principalmente de quatro fatores: se as capturas de tela estão ativadas, se o OCR contínuo está ativado, se a janela principal está sendo exibida e quais plugins estão ativados.

Estes são os resultados do Backglance 0.14.1. Para versões anteriores, veja o [uso de recursos das versões anteriores](./resource-usage-history.md).

- [Resultados no Windows](#resultados-no-windows)
- [Resultados no macOS](#resultados-no-macos)
- [Condições do teste](#condições-do-teste)
- [Dados detalhados](#dados-detalhados)
  - [Dados do Windows](#dados-do-windows)
    - [Cada configuração](#cada-configuração)
    - [Por processo](#por-processo)
    - [Picos breves](#picos-breves)
  - [Dados do macOS](#dados-do-macos)
    - [Cada configuração](#cada-configuração-1)
    - [Por processo](#por-processo-1)
    - [Picos breves](#picos-breves-1)

## Resultados no Windows

| Configuração | Janela principal aberta | Janela principal fechada |
| --- | --- | --- |
| Capturas e OCR contínuo desativados (padrão) | Cerca de 135 MB de memória e 1,0% de CPU | Cerca de 27 MB de memória e 0,6% de CPU |
| Apenas capturas ativadas | Cerca de 135 MB de memória e 1,3% de CPU | Cerca de 28 MB de memória e 0,4% de CPU |
| Capturas e OCR contínuo ativados | Cerca de 380 MB de memória e 3,2% de CPU | Cerca de 280 MB de memória e 2,2% de CPU |
| Plugin Focus | Cerca de 180 MB de memória e 1,6% de CPU | Cerca de 145 MB de memória e 0,6% de CPU |
| Plugin Focus com a ilha | Cerca de 205 MB de memória e 2,0% de CPU | Cerca de 175 MB de memória e 0,7% de CPU |

> 1. Os valores de memória usam a mesma métrica da coluna “Memória” do Gerenciador de Tarefas: o conjunto de trabalho privado.
> 2. O uso de CPU é uma média; 100% significa que um núcleo está totalmente ocupado.
> 3. A potência não foi medida porque o Windows não fornece dados de consumo de energia por processo.
> 4. O uso de GPU é quase nulo, menos de 0,3% no total.
> 5. Ao fechar a janela principal, a versão para Windows suspende os processos web sem encerrá-los. O uso de memória desses processos cai de cerca de 116 MB para cerca de 8 MB em aproximadamente 30 segundos. Com o plugin Focus ativado, ele não cai; veja [Por processo](#por-processo).
> 6. O plugin Focus foi medido com as capturas e o OCR contínuo desativados.

## Resultados no macOS

| Configuração | Janela principal aberta | Janela principal fechada |
| --- | --- | --- |
| Capturas e OCR contínuo desativados (padrão) | Cerca de 195 MB de memória, 3,0% de CPU e 4 mW de potência | Cerca de 45 MB de memória, 0,2% de CPU e menos de 1 mW de potência |
| Apenas capturas ativadas | Cerca de 180 MB de memória, 3,0% de CPU e 8 mW de potência | Cerca de 50 MB de memória, 0,3% de CPU e 5 mW de potência |
| Capturas e OCR contínuo ativados | Cerca de 305 MB de memória, 4,6% de CPU e 54 mW de potência | Cerca de 145 MB de memória, 1,6% de CPU e 43 mW de potência |
| Plugin Focus | Cerca de 220 MB de memória, 3,7% de CPU e 5 mW de potência | Cerca de 90 MB de memória, 1,0% de CPU e 2 mW de potência |
| Plugin Focus com a ilha | Cerca de 255 MB de memória, 4,4% de CPU e 7 mW de potência | Cerca de 135 MB de memória, 1,3% de CPU e 2 mW de potência |

> 1. Os valores de memória usam a mesma métrica da coluna “Memória” do Monitor de Atividade.
> 2. O uso de CPU é uma média; 100% significa que um núcleo está totalmente ocupado.
> 3. A potência é a estimativa média por processo informada pelo macOS. Ela serve para comparar configurações, mas não equivale ao consumo real de energia.
> 4. O uso de GPU é quase nulo, menos de 0,2% no total.
> 5. Ao fechar a janela principal, a versão para macOS encerra o processo web da janela principal. A memória cai cerca de 60–90 segundos depois. Com o plugin Focus ativado, os processos web do plugin continuam em execução; veja [Por processo](#por-processo-1).
> 6. O plugin Focus foi medido com as capturas e o OCR contínuo desativados.

## Condições do teste

- Windows: computador de mesa com AMD Ryzen 9 9950X3D, 64 GB de memória, Windows 11 Pro, Backglance 0.14.1 e o plugin Focus 0.2.5. Durante o teste, o texto foi digitado automaticamente no Bloco de Notas, alternando entre o Bloco de Notas, o Explorador de Arquivos e a Calculadora.
- macOS: MacBook Air com Apple M5, 24 GB de memória, macOS 27, conectado à tomada, com Backglance 0.14.1 e o plugin Focus 0.2.5. Durante o teste, o texto foi digitado automaticamente no TextEdit, alternando entre o TextEdit, o Finder e a Calculadora.
- Uma captura foi feita a cada 30 segundos e também a cada troca de aplicativo. O aplicativo ativo foi alternado a cada 10–25 segundos.
- Cada configuração foi executada primeiro por 90 segundos. Depois, foi medida por 3 minutos com a janela principal aberta. Em seguida, a janela principal foi fechada e, após 45 segundos de espera, a configuração foi medida por mais 3 minutos.
- O Backglance foi reiniciado antes do teste de cada configuração. Após muito tempo de execução contínua, o uso de memória pode ficar acima dos valores da tabela.

Os números representam os dispositivos e as condições de uso destes testes; os resultados podem variar em outros computadores. Cada configuração foi medida uma única vez, então diferenças de alguns décimos de ponto na CPU, e de 10–15 MB de memória com a janela principal aberta, são ruído. Os scripts do teste e os registros completos (em inglês): [Windows](https://github.com/Tomotsugu-dev/Backglance/blob/main/scripts/resource-bench/results/2026-12-20-windows-0.14.1.md), [macOS](https://github.com/Tomotsugu-dev/Backglance/blob/main/scripts/resource-bench/results/2026-12-21-macos-0.14.1.md).

## Dados detalhados

### Dados do Windows

#### Cada configuração

| Configuração | Janela principal | Memória média / pico | CPU média / pico | GPU | Capturas | OCR |
| --- | --- | --- | --- | --- | --- | --- |
| Capturas e OCR contínuo desativados (padrão) | 🟠 Fechada | 27 / 29 MB | 0,6% / 21% | 0 | 0 | 0 |
| Apenas capturas ativadas | 🟠 Fechada | 28 / 30 MB | 0,4% / 3% | 0 | 9 | 0 |
| Capturas e OCR contínuo ativados | 🟠 Fechada | 278 / 311 MB | 2,2% / 40% | 0,27% | 10 | 10 |
| Plugin Focus | 🟠 Fechada | 146 / 149 MB | 0,6% / 6% | 0 | 0 | 0 |
| Plugin Focus com a ilha | 🟠 Fechada | 175 / 179 MB | 0,7% / 6% | 0 | 0 | 0 |
| Capturas e OCR contínuo desativados (padrão) | 🟢 Aberta | 134 / 142 MB | 1,0% / 7% | 0,02% | 0 | 0 |
| Apenas capturas ativadas | 🟢 Aberta | 134 / 138 MB | 1,3% / 9% | 0,01% | 10 | 0 |
| Capturas e OCR contínuo ativados | 🟢 Aberta | 382 / 407 MB | 3,2% / 56% | 0,29% | 10 | 10 |
| Plugin Focus | 🟢 Aberta | 179 / 188 MB | 1,6% / 14% | 0,01% | 0 | 0 |
| Plugin Focus com a ilha | 🟢 Aberta | 207 / 215 MB | 2,0% / 10% | 0,02% | 0 | 0 |

> 1. O pico é o maior valor entre as amostras coletadas a cada 2 segundos.
> 2. As duas últimas colunas mostram quantas capturas foram feitas e quantas foram processadas pelo OCR durante os 3 minutos de medição.

#### Por processo

Memória média de cada processo com a janela principal fechada:

| Processo | Capturas e OCR contínuo desativados (padrão) | Plugin Focus | Plugin Focus com a ilha |
| --- | --- | --- | --- |
| Processo principal do Backglance | 19 MB | 19 MB | 22 MB |
| Processos web de renderização | 0,5 MB (1 processo) | 50 MB (3 processos) | 72 MB (4 processos) |
| Processo web de GPU | 2,4 MB | 35 MB | 37 MB |
| Processo web do navegador | 2,4 MB | 30 MB | 32 MB |
| Processos web de rede, armazenamento e outros | 3,1 MB | 12 MB | 12 MB |

> 1. Os processos web pertencem ao WebView2 do sistema, responsável por exibir a janela principal e as páginas dos plugins. Com a janela principal aberta, eles somam cerca de 116 MB.
> 2. Sem plugins, cerca de 30 segundos depois de fechar a janela principal, os processos web caem para cerca de 8 MB no total. Com o plugin Focus ativado, eles ficam em cerca de 127 MB.
> 3. Ativar o OCR contínuo acrescenta cerca de 250 MB.

#### Picos breves

| Atividade | Pico de CPU |
| --- | --- |
| Fazer uma captura de tela | Cerca de 3% no total |
| Reconhecer o texto de uma captura | Cerca de 40%–56% no total |

> 1. Os picos são médias de 2 segundos. Os valores instantâneos podem ser maiores e durar menos.
> 2. Desta vez, no Windows, foi registrado apenas o pico total de todos os processos.

### Dados do macOS

#### Cada configuração

| Configuração | Janela principal | Memória média / pico | CPU média / pico | GPU | Potência | Capturas | OCR |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Capturas e OCR contínuo desativados (padrão) | 🟠 Fechada | 46 / 59 MB | 0,2% / 3% | 0 | 0,8 mW | 0 | 0 |
| Apenas capturas ativadas | 🟠 Fechada | 50 / 64 MB | 0,3% / 2% | 0 | 4,5 mW | 10 | 0 |
| Capturas e OCR contínuo ativados | 🟠 Fechada | 146 / 183 MB | 1,6% / 53% | 0 | 43 mW | 10 | 10 |
| Plugin Focus | 🟠 Fechada | 88 / 103 MB | 1,0% / 7% | 0 | 1,7 mW | 0 | 0 |
| Plugin Focus com a ilha | 🟠 Fechada | 137 / 142 MB | 1,3% / 7% | 0 | 2,3 mW | 0 | 0 |
| Capturas e OCR contínuo desativados (padrão) | 🟢 Aberta | 194 / 295 MB | 3,0% / 7% | 0,06% | 3,8 mW | 0 | 0 |
| Apenas capturas ativadas | 🟢 Aberta | 180 / 284 MB | 3,0% / 8% | 0,07% | 8,2 mW | 10 | 0 |
| Capturas e OCR contínuo ativados | 🟢 Aberta | 305 / 350 MB | 4,6% / 56% | 0,11% | 54 mW | 10 | 9 |
| Plugin Focus | 🟢 Aberta | 218 / 309 MB | 3,7% / 12% | 0,05% | 4,8 mW | 0 | 0 |
| Plugin Focus com a ilha | 🟢 Aberta | 255 / 366 MB | 4,4% / 12% | 0,04% | 6,5 mW | 0 | 0 |

> 1. O pico é o maior valor entre as amostras coletadas a cada 2 segundos.
> 2. As duas últimas colunas mostram quantas capturas foram feitas e quantas foram processadas pelo OCR durante os 3 minutos de medição.

#### Por processo

Memória média de cada processo com a janela principal fechada:

| Processo | Capturas e OCR contínuo desativados (padrão) | Plugin Focus | Plugin Focus com a ilha |
| --- | --- | --- | --- |
| Processo principal do Backglance | 40 MB | 43 MB | 44 MB |
| Processos de conteúdo web | 0 (nenhum processo) | 26 MB (1 processo) | 73 MB (2 processos) |
| Processo gráfico | 1,1 MB | 15 MB | 15 MB |
| Processo de rede | 4,2 MB | 4,5 MB | 4,6 MB |

> 1. Os três últimos são processos do sistema WebKit, usados para exibir a janela principal e as páginas dos plugins. Com a janela principal aberta, o processo de conteúdo web dela usa cerca de 110–127 MB, e o processo gráfico, cerca de 20 MB.
> 2. O plugin Focus acrescenta um processo de conteúdo web, e a ilha acrescenta mais um. Durante cerca de 7 minutos de medição, o processo da ilha cresceu de 31 MB para 56 MB. Em outra cópia do Backglance que estava em execução havia 19 horas, esses dois processos usavam 40 MB e 67 MB, então o crescimento para em algum momento. Este teste não descobriu onde.
> 3. Com o OCR contínuo ativado, o processo de reconhecimento de texto usa cerca de 94 MB com a janela principal fechada e cerca de 111 MB com ela aberta.

#### Picos breves

| Atividade | Pico de CPU |
| --- | --- |
| Fazer uma captura de tela | Cerca de 2%–3% no processo principal |
| Reconhecer o texto de uma captura | Cerca de 53% no processo de reconhecimento de texto |
| Ao ativar o OCR contínuo, reconhecer as 33 capturas acumuladas | 161%; concluído em cerca de 6 segundos |

> Os picos são médias de 2 segundos. Os valores instantâneos podem ser maiores e durar menos.
