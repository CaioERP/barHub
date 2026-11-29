# barHub

App leve para a barra de tarefas do Windows 11. Ele mostra a bateria dos acessórios sem fio direto na barra, com ícone e porcentagem, ao lado da setinha `^`.

Mais para frente, um clique nos números vai abrir um painel com:
- botões rápidos (microfone, saída de áudio, Pomodoro, manter acordado, capturar tela),
- detalhes das baterias,
- a música tocando,
- uso do sistema.

Feito em **Rust**, nativo (Win32 + Direct2D), para rodar 24/7 gastando o mínimo. Medido no PC do dono: cerca de 5 a 6 MB de memória e uso de processador perto de zero.

![barHub na barra](docs/img/m1-strip.png)

## Status

**Funcionando: baterias na barra (M1 e M1.5).**
- Os números aparecem ao lado da `^`. Quando falta espaço, o app usa uma versão compacta e, em último caso, ícones na bandeja.
- **Clique direito** nos números abre um menu com cada aparelho: desmarque para **ocultar da barra**. Embaixo fica o **Sair**. A escolha fica salva.
- Se todos os aparelhos estiverem ocultos, sobra um ícone simples de bateria na bandeja, com o mesmo menu.

Ainda vem pela frente: o painel (M2) e a configuração, os avisos de bateria baixa e iniciar com o Windows (M3).

- Design: [docs/superpowers/specs/2026-11-28-barhub-design.md](docs/superpowers/specs/2026-11-28-barhub-design.md)
- Notas medidas no hardware: [docs/hardware-notes.md](docs/hardware-notes.md)

## Aparelhos suportados

| O quê | Como é reconhecido | Testado em |
|---|---|---|
| Mouses e receptores **Rapoo** (2.4 GHz) | qualquer receptor VID `24AE` que tenha a coleção `FF00:0002` | Rapoo VT7 (24AE:1413) |
| Fones **MCHOSE** (2.4 GHz) | qualquer receptor VID `291D` que tenha a coleção `FF90:0001` | MCHOSE V9 PRO (291D:385D) |
| Qualquer aparelho **Bluetooth** cuja bateria o Windows já mostra | propriedade de bateria do próprio Windows | ainda não testado com aparelho real |

Aparelhos de outras marcas com receptor próprio (Logitech, Razer...) ainda não são lidos. Para investigar um aparelho novo, use `cargo run --bin hidprobe -- <vid:pid>` ou `hidprobe --scan`.

## Compilar

Toolchain Rust `stable-x86_64-pc-windows-gnu` com o LLVM-MinGW no PATH. Depois: `cargo build --release`. O executável sai em `target\release\barhub.exe`.

## Inspiração

[BatteryHub / Wireless Device Battery Monitor](https://git.krisgfx.com/krisgfx/Wireless-Device-Battery-Monitor) foi usado como referência de protocolo. Nenhum código dele é copiado.
