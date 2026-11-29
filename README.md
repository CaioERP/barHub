<div align="center">

# barHub

**A bateria do seu fone e do seu mouse sem fio, direto na barra do Windows 11.**

Leve, nativo, feito para ficar ligado o dia todo sem você perceber.

![barHub na barra de tarefas](docs/img/barra.png)

[**⬇ Baixar a última versão**](https://github.com/CaioERP/barHub/releases/latest) · Windows 11 · ~700 KB · sem instalação

</div>

---

## O que ele faz

- **Bateria na barra.** Ícone e porcentagem de cada aparelho, ao lado da setinha `^`. Fica laranja quando a carga baixa de 20% e apagado quando o aparelho está desligado ou dormindo.
- **Painel rápido com um clique.** Clique nos números para abrir:

<img src="docs/img/painel.png" alt="Painel do barHub" width="340" align="right">

- **Microfone:** muta e desmuta.
- **Saída de áudio:** troca entre fone, caixas, monitor...
- **Pomodoro:** 25 minutos, com aviso no fim.
- **Manter acordado:** impede o PC de dormir.
- **Capturar tela:** abre a Ferramenta de Captura.
- **Baterias em detalhe:** porcentagem e estado.
- **Música tocando:** de qualquer app (Spotify, navegador...), com capa, anterior, play/pause e próxima.
- **Sistema:** uso de CPU, memória e GPU.

**Você decide o que aparece.** Clique com o botão direito nos números e desmarque um aparelho para tirá-lo da barra.

**Quase não pesa.** Uns 5 MB de memória com o painel fechado e processador perto de 0%.

<br clear="right">

## Aparelhos compatíveis

| Aparelho | Funciona? |
|---|---|
| Mouses e receptores **Rapoo** (2.4 GHz) | ✅ Testado no Rapoo VT7. Outros modelos Rapoo que usam o mesmo tipo de receptor devem funcionar. |
| Fones **MCHOSE** (2.4 GHz) | ✅ Testado no MCHOSE V9 PRO. |
| Qualquer aparelho **Bluetooth** cuja bateria aparece nas Configurações do Windows | ✅ Lido direto do Windows (ainda não testado com aparelho real). |
| Outras marcas com receptor próprio (Logitech, Razer, 8BitDo...) | ❌ Ainda não. Veja [Meu aparelho não aparece](#meu-aparelho-não-aparece). |

## Como usar

1. Baixe o `barhub.exe` na página de [Releases](https://github.com/CaioERP/barHub/releases/latest).
2. Coloque-o numa pasta fixa, por exemplo `C:\Programas\barHub\`.
3. Dê dois cliques. Os números aparecem na barra, ao lado da `^`.

> **O Windows mostrou "O Windows protegeu o computador"?** Isso acontece com programas novos sem assinatura digital paga. Clique em **Mais informações → Executar assim mesmo**. O código está todo aqui, aberto.

**Para abrir junto com o Windows:** clique direito nos números e marque **Iniciar com o Windows**. Se você mover o `barhub.exe` de pasta depois, marque de novo.

**Comandos:**

| Você quer | Faça |
|---|---|
| Abrir o painel | Clique nos números da barra |
| Fechar o painel | Clique fora, clique nos números de novo ou aperte `Esc` |
| Esconder ou mostrar um aparelho | Clique direito nos números e marque ou desmarque |
| Abrir junto com o Windows | Clique direito nos números → **Iniciar com o Windows** |
| Fechar o barHub | Clique direito nos números → **Sair** |

## Perguntas frequentes

**Os números não aparecem, só um ícone na bandeja.**
Quando a barra está cheia de apps abertos, o barHub não cobre os ícones do Windows: ele mostra uma versão compacta e, se nem ela couber, passa para ícones na bandeja. O Windows 11 costuma esconder ícones novos atrás da `^`. Arraste-os para fora para deixá-los sempre visíveis.

**Um aparelho aparece com "—".**
Ele está desligado, dormindo ou ainda não mandou a bateria. O mouse Rapoo, por exemplo, só manda a bateria quando está acordado. Mexa nele e espere alguns segundos.

<a id="meu-aparelho-não-aparece"></a>
**Meu aparelho não aparece.**
Cada fabricante usa seu próprio "idioma" para informar a bateria pelo receptor. Por enquanto o barHub entende Rapoo, MCHOSE e Bluetooth. Abra uma [issue](https://github.com/CaioERP/barHub/issues) com a marca e o modelo. A ferramenta `hidprobe` (veja abaixo) ajuda a descobrir o "idioma" de um aparelho novo.

**Onde ficam os arquivos do barHub?**
Em `%LOCALAPPDATA%\barHub`:
- `devices.txt` guarda os aparelhos conhecidos e quais estão escondidos,
- `barhub.log` é o registro do app, útil para relatar problemas.

**Como desinstalar?**
1. Clique direito nos números, desmarque **Iniciar com o Windows** e clique em **Sair**.
2. Apague o `barhub.exe`.
3. Se quiser, apague a pasta `%LOCALAPPDATA%\barHub`.

## Para desenvolvedores

Feito em **Rust**, nativo: Win32, Direct2D e DirectWrite, com HID via `hidapi`. Um processo só, sem runtime assíncrono.

```powershell
# Toolchain: Rust stable-x86_64-pc-windows-gnu + LLVM-MinGW no PATH
cargo build --release          # gera target\release\barhub.exe
cargo test                     # testes unitários
```

Ferramentas de diagnóstico incluídas:

| Comando | Para quê |
|---|---|
| `cargo run --bin hidprobe -- --scan` | Lista todos os aparelhos HID e diz quais declaram bateria no formato padrão. |
| `cargo run --bin hidprobe -- <vid:pid> --seconds 60` | Mostra os bytes que um receptor envia, para descobrir o protocolo dele. |
| `cargo run --bin taskbarprobe` | Mede a barra de tarefas: posição, espaço livre e bandeja. |

**Documentação:**
- [Design](docs/superpowers/specs/2026-11-28-barhub-design.md)
- [Notas medidas no hardware](docs/hardware-notes.md)
- [Planos de implementação](docs/superpowers/plans/)

## Créditos

- Protocolos de bateria pesquisados com a ajuda do [BatteryHub / Wireless Device Battery Monitor](https://git.krisgfx.com/krisgfx/Wireless-Device-Battery-Monitor). Nenhum código dele foi copiado; os protocolos foram reimplementados e confirmados em aparelhos reais.
- Licença [MIT](LICENSE).
