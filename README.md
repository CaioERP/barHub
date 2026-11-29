# barHub

App leve para a barra de tarefas do Windows 11. Mostra a bateria dos acessórios sem fio direto na barra (ícone + porcentagem). Com um clique, abre um painel com:
- botões rápidos (microfone, saída de áudio, Pomodoro, manter acordado, capturar tela),
- detalhes das baterias,
- a música tocando,
- uso do sistema.

Feito em **Rust**, nativo (Win32 + Direct2D), para rodar 24/7 gastando o mínimo de memória possível.

## Status

Em fase de design. Ainda não há código.

- Documento de design: [docs/superpowers/specs/2026-11-28-barhub-design.md](docs/superpowers/specs/2026-11-28-barhub-design.md)
- Mockups (quadro de ideias, privado): https://claude.ai/artifact/B4oAXL4ZEjFJ4NAgfoojv4

## Aparelhos suportados (alvo da v1)

| Aparelho | Conexão | USB VID:PID |
|---|---|---|
| Fone MCHOSE V9 PRO | receptor 2.4 GHz | 291D:385D |
| Mouse Rapoo | receptor 2.4 GHz | 24AE:1413 |

## Inspiração

[BatteryHub / Wireless Device Battery Monitor](https://git.krisgfx.com/krisgfx/Wireless-Device-Battery-Monitor) foi usado como referência de protocolo. Nenhum código dele é copiado.
