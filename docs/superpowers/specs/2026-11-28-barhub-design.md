# barHub — documento de design

Data: 2026-11-28 · Status: rascunho para aprovação

Referência visual: quadro "barHub — ideias de design", prancheta **"Escolhido · D com baterias na barra"** (https://claude.ai/artifact/B4oAXL4ZEjFJ4NAgfoojv4).

Legenda: o que não tem marca foi decidido pelo dono do projeto na conversa. **[decisão do designer]** marca escolhas que eu (Claude) fiz e que ele pode corrigir.

---

## 1. Intenção e o porquê

O barHub é um app para Windows 11 que fica na barra de tarefas e mostra, de relance, a bateria dos acessórios sem fio. Com um clique, abre um painel com informações e atalhos menos usados.

O porquê é pessoal: o dono quer **criar algo próprio e ter liberdade total para deixar do jeito dele**. Já existe um app parecido e bom, o BatteryHub (C++/Win32, GPL-3, https://git.krisgfx.com/krisgfx/Wireless-Device-Battery-Monitor). Ele serve de inspiração e de referência de protocolo, mas não é o produto. Usar o BatteryHub pronto não atende ao objetivo.

Consequência para quem constrói: o dono personaliza o app pelo **arquivo de configuração**, sem recompilar (ver §6.7). **O código em si é mantido por agentes de IA** (Claude, com workers Gemini via orquestração do Orca), não pelo dono, que disse que não se importa com o código. Por isso o código deve ser legível para agentes:
- módulos pequenos, cada um com uma responsabilidade,
- nomes e comentários em inglês,
- `unsafe` (COM/Win32) concentrado em camadas finas,
- threads e canais em vez de um runtime assíncrono, a menos que surja necessidade.

## 2. Objetivos (versão 1)

1. **Na barra:** só as baterias, ícone + porcentagem, do **fone** e do **mouse**, ao lado da setinha "mostrar ícones ocultos" da bandeja. Nada mais fica visível na barra.
2. **Clique nos números:** abre um painel no estilo das Configurações rápidas do Windows 11 (prancheta "Escolhido"). Clicar de novo, ou fora dele, fecha o painel.
3. **Conteúdo do painel**, de cima para baixo:
   - **Botões de liga e desliga:** Microfone (mutar/desmutar), Saída de áudio (alterna entre os dispositivos de saída), Pomodoro, Manter acordado, Capturar tela.
   - **Baterias com detalhe:** nome, modelo, barra, porcentagem, estado (descarregando, carregando, cheio, dormindo/desconectado) e tempo estimado restante ("~5 h").
   - **Música:** o que está tocando no momento (título, artista/álbum, progresso), com anterior, play/pause e próxima.
   - **Sistema:** CPU %, memória usada/total e GPU.
4. **Rodar 24/7 em segundo plano** gastando o mínimo possível (ver §4).

### Aparelhos do dono (alvo da v1)

| Aparelho | Conexão | USB VID:PID |
|---|---|---|
| Fone MCHOSE V9 PRO | receptor 2.4 GHz próprio | 291D:385D |
| Mouse Rapoo | receptor 2.4 GHz próprio | 24AE:1413 |

Encontrados na máquina dele via `Get-PnpDevice` em 2026-11-28.

## 3. Fora da v1 e anti-objetivos

**Fora da v1, mas a arquitetura deve permitir somar depois:**
- "Não perturbe": o dono descartou, e o Windows não oferece API pública para isso.
- Outras marcas e aparelhos, Bluetooth, controles. A leitura de bateria deve ser plugável por aparelho (§6.2), para somar marcas sem mexer no resto.
- Mostrar música, microfone ou timer na barra. O dono quer só baterias lá.
- Histórico e gráficos de bateria, dashboard, atalhos de teclado globais.
- Instalador e atualização automática.
- Barras de tarefas em monitores secundários. A v1 usa só a barra principal **[decisão do designer]**.

**Anti-objetivos.** Seria um fracasso mesmo que "funcione":
- Consumir memória ou CPU de forma perceptível. **Meta (não é limite rígido) [decisão do designer]: ≤ 15 MB de memória privada (private bytes, não working set) parado**, e CPU ≈ 0% com o painel fechado. A meta deve ser medida cedo. Para cumpri-la:
  - os recursos Direct2D do painel são criados ao abrir e liberados ao fechar,
  - a inscrição em eventos de mídia e as partes WinRT só começam quando precisam.
  
  Um processo só. Separar o painel em outro processo só se a medição mostrar que é necessário.
- Ficar checando coisas sem parar ou redesenhar sem necessidade.
- **Sobrepor ou cobrir os ícones do Windows na barra.** Os ícones centrais, a bandeja e o botão de Widgets têm prioridade. Se não houver espaço, o barHub recua (§6.1).
- Travar, deixar o Explorer instável ou "sumir" sem aviso depois de dias rodando.
- Copiar código do BatteryHub, que é GPL-3. Os protocolos devem ser reimplementados a partir da descrição em §6.3, sem copiar o código.
  - **Quem constrói pode ler** a documentação de protocolo do BatteryHub (`docs/*.md`) e capturas de bytes para tirar dúvidas, mas **não copia nem traduz linha a linha** o código-fonte dele **[decisão do designer]**.
  - Cada decodificador de protocolo leva um comentário curto dizendo de onde veio a informação (documentação do BatteryHub, captura própria etc.).
  - O repositório é privado. A licença do barHub fica para quando o dono decidir publicar.

## 4. Restrições

- **Plataforma:** Windows 11 (a máquina do dono está no build 26200), x64.
- **Linguagem:** **Rust**, com a crate oficial da Microsoft (`windows`) para Win32, COM e WinRT. Escolhido pelo dono por ser a opção mais leve possível.
- **Interface nativa:** Win32 + Direct2D/DirectWrite. Nada de webview, Electron ou Tauri.
- **Sem API oficial para conteúdo na barra:** o Windows 11 removeu as deskbands. A técnica usada pelo TrafficMonitor e pelo BatteryHub é uma janela própria encaixada na barra (§6.1). Atualizações do Windows podem quebrar o encaixe, então é obrigatório ter um modo reserva.
- **Orientado a eventos:** dados que o Windows ou os aparelhos já avisam sozinhos (mídia, mudança de dispositivo de áudio, relatórios que o fone e o mouse enviam) não devem ser consultados em loop.

## 5. Abordagens consideradas

**O produto: fork do BatteryHub, construir em cima dele ou do zero?**
- Fork: já funciona, mas herda a GPL-3 e uma base grande em C++ que não é do dono.
- Construir em cima: o barHub leria o `status.json` do BatteryHub. Isso dispensa os protocolos, mas exige o BatteryHub rodando junto e deixa o dono dependente de outro app.
- **Do zero, usando o BatteryHub só como referência de protocolo.** Escolhido. É o único caminho que atende ao "quero criar e deixar do meu jeito".

**Tecnologia da interface:**
- C# (WPF/WinUI), com uns 40–100 MB de RAM parado: visual fácil de ajustar, mas pesado.
- Tauri (HTML/CSS), com uns 30–80 MB: o visual mais fácil de todos, mas também pesado.
- Electron, com 150–300 MB: descartado para algo que roda 24/7.
- **Nativo**, com uns 5–15 MB. Escolhido: o dono pediu "a mais leve possível".

**Linguagem nativa:**
- C++: a mesma linguagem das referências (BatteryHub, TrafficMonitor), com mais exemplos. Em troca, a configuração é mais chata (Visual Studio) e erros de memória viram travamentos depois de dias rodando.
- **Rust.** Escolhido, seguindo a recomendação do designer: `cargo` com um comando só, a crate oficial `windows`, o compilador barrando a maioria dos vazamentos e travamentos (importante para 24/7), e reescrita obrigatória que mantém o projeto longe da GPL.

## 6. Como funciona

### 6.1 Presença na barra

- Uma janela própria, filha de `Shell_TrayWnd` (ou sobreposta a ela, com a mesma geometria), desenhada com Direct2D e fundo transparente ou casado com a barra. Ela fica **imediatamente à esquerda** da área de notificação (a setinha `^`).
- **Conteúdo:** para cada aparelho, um ícone + "NN%", na mesma fonte e tamanho do relógio (Segoe UI Variable, ~12–13 px a 100% de escala). A largura acompanha o conteúdo.
- **Cores [decisão do designer]:** texto normal na cor do texto da barra (segue o tema claro/escuro do Windows). Abaixo de 20%, âmbar (`#f7b955`). Carregando, um raio no ícone. Desconectado ou dormindo, ícone apagado e "—".
- **Posicionamento:** recalcular quando a barra mudar:
  - tamanho ou posição da área de notificação,
  - alinhamento (`TaskbarAl`),
  - DPI,
  - ocultar automaticamente,
  - reinício do Explorer (mensagem `TaskbarCreated`).
- **Não sobrepor:** se o espaço livre entre os ícones centrais e a bandeja for menor que a largura necessária, primeiro esconder os ícones de aparelho (só números). Se ainda faltar espaço, cair no modo reserva **[decisão do designer]**.
- **Medir o espaço livre [decisão do designer]:** os botões de apps da barra do Windows 11 são XAML, sem janelas Win32. Por isso:
  - Consultar a posição do último botão com UI Automation **só quando a barra muda** (eventos de layout, abrir ou fechar janelas de app). Nunca em loop.
  - Se a UIA falhar, usar uma estimativa conservadora (largura da barra, menos a bandeja, menos a reserva central calculada pelo número de botões).
  - A UIA é carregada só para essa consulta.
- **Ambiente do dono:** dois monitores, 1920×1080 (principal, onde fica o barHub) e 1366×768, escala 100%. Alinhamento centralizado e Widgets no padrão (sem configuração personalizada no registro).
- **Modo reserva:** se o encaixe falhar ou não houver espaço, usar um **ícone na bandeja por aparelho**, com a porcentagem desenhada dentro do ícone. Clicar nele abre o mesmo painel. O Windows 11 põe ícones novos escondidos no menu `^`, então na primeira vez que o modo reserva for ativado, mostrar uma notificação explicando como fixar os ícones. Isso é aceitável na v1 **[decisão do designer]**.
- **Interação:**
  - clique esquerdo alterna o painel,
  - clique direito abre um menu mínimo: Abrir configuração, Iniciar com o Windows (liga/desliga), Sair,
  - passar o mouse mostra a dica nativa com nome, porcentagem e estado.

### 6.2 Arquitetura

Um processo, com:

- **Thread de UI:** a janela da barra, o painel e o laço de mensagens Win32.
- **Leitores de bateria:** um módulo por aparelho, todos atrás de um trait comum. A forma sugerida é `detect()`, `start()` e a emissão de `BatteryReading { device_id, percent: Option<u8>, state, timestamp }`. Cada leitor roda na sua thread ou com I/O assíncrono e manda leituras para a UI por um canal. A UI só redesenha quando um valor exibido muda.
- **Serviços:** mídia, áudio, sistema, Pomodoro e manter acordado. Cada um expõe estado e comandos para o painel.
- **Hotplug:** detectar receptores conectados e desconectados (notificação de interface de dispositivo HID) sem precisar reiniciar.

### 6.3 Protocolos de bateria

**Fone MCHOSE V9 PRO (291D:385D)**, descrito a partir do driver `src/drivers/mchose_v9pro.cpp` do BatteryHub (protocolo "BLK" Sonix/CMedia, testado nesse modelo):
- Coleção HID do fabricante: usage page `0xFF90`, usage `0x0001`, relatórios de entrada e saída com ≥ 64 bytes.
- **Pedido:** escrever um quadro de 64 bytes `55 65 01 00 … 00` (report ID `0x55`, comando `0x65`).
- **Resposta:** ler os relatórios de entrada por até ~1 s e aceitar o que tiver `r[0]=0x55` e `r[1]=0x65`. `r[2]` é a porcentagem (descartar se > 100) e `r[3]` é o estado:
  - 2 = descarregando,
  - 3 = carregando,
  - 4 = cheio,
  - 0x1A = dormindo (manter a última leitura, apagada).
- O fone também **envia esse mesmo quadro sozinho**. Escutar continuamente e pedir no máximo a cada 60 s (ou só ao detectar o receptor), por segurança.
- Incerteza: o comentário do BatteryHub fala em "65 bytes", mas o código escreve 64. O construtor deve conferir o tamanho do relatório na tabela HID real.

**Mouse Rapoo (24AE:1413)**, descrito a partir do driver genérico `src/drivers/rapoo.cpp` e de `docs/rapoo.md` do BatteryHub. Esse PID **não foi testado** lá. A tabela de nomes chama o modelo de "Rapoo VT7".
- Coleção do fabricante: usage page `0xFF00`, usage `0x0002`, relatório de entrada de 16 ou 19 bytes.
- **Passivo:** não envia nada, só lê os relatórios de status que o receptor manda sozinho.
- Relatório `0x07`, contando o report ID como byte 0:
  - byte 1, metade baixa: conexão (0 receptor, 1 Bluetooth, 2 cabo),
  - byte 7: estado (0 inválido, 1 descarregando, 2 carregando),
  - **byte 8: porcentagem**.
- Exemplo: `07 20 03 20 03 20 03 01 19 …` significa receptor, descarregando, 25%.
- **Risco:** outras revisões de firmware da Rapoo usam relatórios diferentes. O receptor do dono tem várias coleções "definidas pelo fornecedor", o que é promissor, mas os bytes desse receptor ainda precisam ser confirmados.
- **Decisão do dono: testar na prática.** Durante a implementação, o agente testa direto no receptor conectado nesta máquina:
  - listar as coleções HID,
  - escutar os relatórios,
  - comparar com o formato acima,
  - investigar até funcionar (por exemplo, mexer e carregar o mouse para ver quais bytes mudam).
- O fone **não espera** pelo mouse: os dois leitores são independentes. Enquanto o mouse não estiver resolvido, ele aparece como "—" (sem leitura) **[decisão do designer]**.

### 6.4 Estimativa de tempo restante [decisão do designer]

- Calcular a taxa de descarga a partir das leituras dos últimos dias, guardadas num arquivo pequeno no disco (só porcentagem + horário por aparelho, com limite de tamanho).
- Mostrar "~X h", ou "~X dias" acima de 48 h, só quando houver dados suficientes. Antes disso, não mostrar nada.
- Carregando: "carregando" no lugar do tempo.

### 6.5 Painel

- Uma janela popup sem borda, ancorada acima dos números na barra e alinhada à direita deles. Cantos arredondados de 8–12 px, fundo escuro ou claro conforme o tema do Windows, com Mica/Acrylic se for barato **[decisão do designer]**.
- Fecha ao perder o foco, com Esc ou com um novo clique nos números.
- Usável pelo teclado (Tab, Enter, Esc) **[decisão do designer]**. O suporte completo a leitores de tela, com provedores de UI Automation para o painel desenhado à mão, fica **fora da v1** pelo custo (~15–20% do trabalho do painel). Os números da barra têm dica nativa e nome acessível.

**Botões:**
- **Microfone:** muta ou desmuta o dispositivo de captura padrão (`IAudioEndpointVolume::SetMute`). O estado reflete mudanças feitas fora do app.
- **Saída de áudio:** mostra o dispositivo de saída padrão atual. O clique alterna para o próximo dispositivo ativo. Isso exige a interface COM não documentada `IPolicyConfig`; se ela falhar, abrir as configurações de som do Windows.
- **Pomodoro:** 25 min. O botão mostra o tempo restante enquanto está rodando. Ao terminar, aparece uma notificação do Windows. Nada aparece na barra **[decisão do designer]**.
- **Manter acordado:** `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED)` enquanto estiver ligado.
- **Capturar tela:** abre `ms-screenclip:` (Ferramenta de Captura).

**Música:**
- Usa `GlobalSystemMediaTransportControlsSessionManager`, a sessão atual, e reage a eventos (sem consultar em loop).
- Mostra título, artista ou álbum, miniatura se houver, tempo e progresso. O progresso só anda enquanto o painel está aberto.
- Sem sessão de mídia, mostra "Nada tocando".

**Sistema (atualiza a cada 1–2 s, só com o painel aberto):**
- CPU %: `GetSystemTimes`.
- Memória: `GlobalMemoryStatusEx`.
- GPU: **uso %** do contador PDH "GPU Engine" **[decisão do designer]**. O mockup mostra temperatura (52°C), mas temperatura exige API do fabricante (NVML, ADL), então fica para depois.

### 6.6 Notificações [decisão do designer]

- Notificação do Windows quando um aparelho cair abaixo de 15%, uma vez por ciclo de descarga.
- Notificação de fim do Pomodoro.

### 6.7 Configuração (o "do meu jeito")

Arquivo `%APPDATA%\barHub\config.toml`, criado com valores padrão na primeira execução e **recarregado sozinho quando é salvo**. Campos:
- **Aparelhos:** quais aparecem, a ordem e um apelido.
- **Aparência:** limiar de bateria baixa, cores (texto, baixa, destaque do painel), fonte e tamanho, e se mostra o ícone ao lado do número.
- **Painel:** quais seções e botões aparecem.
- **Pomodoro:** duração.
- **Notificações:** liga/desliga e limiar.
- **Iniciar com o Windows:** liga/desliga (chave `Run` do usuário).

### 6.8 Robustez

- **Uma instância só** (mutex nomeado).
- **Receptor desconectado ou fone desligado:** estado "desconectado", sem travar. Reconectar volta a ler sozinho.
- **Explorer reiniciou:** reencaixar ao receber `TaskbarCreated`.
- **Log** em arquivo com tamanho limitado, em `%LOCALAPPDATA%\barHub\`, para diagnosticar problemas de dias rodando.

## 7. O que fica para quem constrói

- A organização de módulos e crates (por exemplo, `hidapi` ou a API HID do próprio Windows, `toml`, `serde`, um runtime assíncrono ou só threads).
- A estrutura de threads e canais.
- Os ícones (vetoriais desenhados em Direct2D ou de uma fonte de ícones como Segoe Fluent Icons).
- Os detalhes do encaixe na barra (filha versus sobreposta), desde que cumpra §6.1 e os anti-objetivos.
- O formato exato do arquivo de histórico de bateria.
- A estratégia de testes: decodificação de protocolos e cálculo de estimativa com testes unitários sobre bytes capturados. A UI e o encaixe testados manualmente.

**Como a implementação acontece:** o plano é executado com orquestração do Orca, com workers Gemini ajudando nas tarefas, pedido do dono. As tarefas devem ser recortadas para que possam ser feitas em paralelo onde der: leitores de bateria, serviços e UI são independentes atrás das interfaces de §6.2.

## 8. Ordem sugerida e riscos

1. **Teste na prática da leitura:** confirmar, nos receptores reais desta máquina, que os dois entregam a porcentagem com os bytes de §6.3. É o maior risco técnico, principalmente no Rapoo 1413. Se o Rapoo for diferente, investigar ali mesmo (§6.3). O que for aprendido vira teste unitário com os bytes capturados.
2. Encaixe na barra com números fixos, cobrindo posicionamento, DPI, tema e modo reserva.
3. Ligar as leituras reais à barra.
4. Painel: baterias, música, botões e sistema.
5. Configuração, notificações e iniciar com o Windows.

Riscos:
- o protocolo do Rapoo diferir no 1413,
- uma atualização do Windows quebrar o encaixe (por isso o modo reserva),
- a `IPolicyConfig` ser instável entre versões,
- a meta de memória com Direct2D e WinRT carregados (medir cedo).

## 9. Vários aparelhos (etapa M1.5, aprovada em 2026-11-28)

**Por quê:** o dono vai mandar o barHub para amigos que têm outros mouses e fones. Nas palavras dele: "faça a solução que cobre a maioria das situações mas não precisa ser 100%, funcionando os meus já está ok".

**O que entra:**
1. **Bluetooth de qualquer marca.**
   - O barHub lê a porcentagem que o próprio Windows já conhece, a mesma das Configurações: a propriedade `DEVPKEY_Bluetooth_Battery` dos aparelhos BTHENUM/BTHLE.
   - Ele não fala diretamente com o aparelho e consulta essa propriedade a cada 60 s.
2. **Famílias reconhecidas pelo formato, não pelo modelo.**
   - **Rapoo:** qualquer receptor VID `24AE` que tenha a coleção `FF00:0002`, lido passivamente com o relatório 07.
   - **MCHOSE:** qualquer receptor VID `291D` que tenha a coleção `FF90:0001`, com consulta e resposta `55 65`.
   - Um PID novo da mesma família funciona sem mudar o código.
3. **A barra mostra todos os aparelhos conhecidos, quantos forem.**
   - O nome vem do próprio aparelho: a "product string" do HID ou o nome amigável do Bluetooth.
   - O tipo é deduzido:
     - Coleção de mouse (`0001:0002`) → mouse.
     - Telefonia (`000B`) ou família MCHOSE → fone.
     - Só teclado (`0001:0006`) → teclado.
     - Qualquer outra coisa → "outro", com um ícone genérico de bateria.
   - A ordem é: fones, mouses, teclados, outros, e depois pelo nome.
   - Um aparelho já visto que desliga continua aparecendo como "—" apagado, como hoje.
4. **Ocultar itens da barra.**
   - O clique direito nos números (ou num ícone de reserva) abre um menu com cada aparelho conhecido e uma marca "mostrar na barra". Embaixo vem o "Sair".
   - A escolha vale na hora e fica salva em `%LOCALAPPDATA%\barHub`, junto com a lista de aparelhos conhecidos.
   - Um aparelho oculto continua sendo lido, e no M2 ele aparece no painel.

**Fora (por ora):**
- Logitech (HID++), Razer, controles e um modo diagnóstico para amigos.
- Se um amigo precisar de algum deles, entra depois com o `hidprobe`.
- Aparelho com receptor de marca não reconhecida simplesmente não aparece.

**Medido no PC do dono:** nenhum dos aparelhos 2.4 GHz declara o uso padrão de bateria do HID (Rapoo, MCHOSE, Akko, 8BitDo). Por isso não vale a pena implementar a leitura genérica de HID.
