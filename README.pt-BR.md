<div align="center">

# ELO-DB-AI

**Memória para agentes de programação: a regra certa, na hora certa, na sua máquina.**

[![CI](https://github.com/anjoscd/elo-db-ai/actions/workflows/ci.yml/badge.svg)](https://github.com/anjoscd/elo-db-ai/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/anjoscd/elo-db-ai)](https://github.com/anjoscd/elo-db-ai/releases/latest)
[![Licença: FSL-1.1-ALv2](https://img.shields.io/badge/licen%C3%A7a-FSL--1.1--ALv2-blue)](LICENSE)

[Para começar](#para-começar) · [Como funciona](#como-funciona) · [Ligue o seu app](#ligue-o-seu-app) · [Comandos](#comandos-mais-usados) · [Documentação](#documentação) · [English](README.md)

</div>

---

Agentes de programação esquecem as suas regras de uma conversa para outra. Colar todas as regras em todo pedido não resolve: a regra que importa se perde no meio das outras. **O ELO guarda as suas regras e decisões num banco local e entrega ao agente só as que valem para o que ele está fazendo agora.**

Funciona com Claude Code, Codex, Gemini CLI, Cursor, GitHub Copilot e qualquer editor que fale MCP. Um único binário em Rust (`elo`), sem conta e sem rede.

## Por que o ELO

|  | Um arquivo grande de regras | ELO |
|---|---|---|
| O que o agente recebe | Todas as regras, em todo pedido | Só o que vale para este pedido e este arquivo |
| Tamanho por pedido (teste às cegas) | ≈5,4 KB | ≈1,4 KB |
| Uma regra sobre um arquivo | Perdida no meio da lista | Entregue logo antes de mexer naquele arquivo |
| Decisões antigas | Ficam até alguém apagar | As substituídas deixam de ser enviadas |
| Comandos arriscados | Ficam a critério do agente | Travas podem pedir confirmação ou bloquear |
| Onde ficam os seus dados | Onde o arquivo for parar | Só em `.elo/`, na sua máquina |

Num teste às cegas com pedidos reais, a seleção do ELO venceu o "colar todas as regras" em **74%** dos casos decididos, com cerca de um quarto dos bytes.

## Como funciona

```mermaid
flowchart LR
    A[Você escreve um pedido] --> B[O ELO escolhe o que vale:<br/>projeto, palavras, arquivos]
    B --> C[O agente trabalha<br/>só com esse contexto]
    C --> D{O agente vai editar<br/>um arquivo ou rodar um comando}
    D --> E[O ELO manda as regras daquele arquivo<br/>e confere as travas]
    E --> C
```

Por exemplo, logo antes de o agente abrir `db/migrations/0042_orders.sql`, ele recebe:

```text
[law · project:api · via file db/migrations/*] law-migrations: Nunca edite uma migração já aplicada; crie uma nova.
```

E um pedido sobre deploy traz só o que vale para deploy, mais indicações curtas que o agente pode abrir se precisar:

```text
[law · global · via keyword] law-deploy: Rode todos os testes antes de qualquer deploy.
+2 more on project:api (deploy-checklist: Lista do deploy, dec-staging: Staging primeiro) → elo context project:api --ids deploy-checklist,dec-staging
```

## Para começar

**1. Instale.** Baixe o arquivo do seu sistema em [Releases](https://github.com/anjoscd/elo-db-ai/releases/latest) (macOS e Linux, Intel e ARM, com `SHA256SUMS`) e ponha o `elo` no seu `PATH`. Ou compile com o Rust ([rustup.rs](https://rustup.rs)):

```sh
cargo install --git https://github.com/anjoscd/elo-db-ai --locked
```

**2. Crie a memória** na pasta em que você trabalha e escreva a sua primeira lei:

```sh
elo init
elo add law --scope global --as-user --id law-secrets \
  --title "Proteger segredos" --body "Nunca faça commit de credenciais." \
  --triggers credenciais,segredos
```

```text
added law law-secrets
```

**3. Ligue a sua ferramenta.** O `elo setup` mostra a configuração e o arquivo onde ela vai:

```sh
elo setup claude    # ou: codex, gemini, cursor, copilot, vscode, windsurf, zed, jetbrains
```

```text
# ~/.claude/settings.json
{
  "hooks": {
  ...
```

Junte isso ao arquivo indicado, e o próximo pedido que falar de credenciais já leva a lei. Rode `elo doctor` quando quiser conferir a instalação.

## Recursos

- 🧠 **Memória com tipos e escopos.** Leis, regras, decisões, notas e armadilhas, globais ou por projeto, achadas por palavra ou pelo caminho do arquivo. [Mais](docs/GUIA.pt-BR.md#memória-e-consulta)
- 🎯 **Contexto pequeno e certeiro.** Cada pedido tem um limite de bytes; o que não cabe vai como indicação de uma linha.
- 📁 **Regras presas a arquivos.** Uma regra sobre `migrations/` chega antes de o agente mexer numa migração, e não em todo pedido.
- 🛡️ **Travas.** Registram, pedem confirmação ou bloqueiam comandos arriscados, como force-push, publicar ou apagar. [Mais](docs/GUIA.pt-BR.md#travas)
- 🗺️ **Mapa de código.** Quem chama quem em JavaScript, TypeScript e Rust (com o rust-analyzer, quando instalado), e o que um diff do git toca. [Mais](docs/GUIA.pt-BR.md#mapa-de-código)
- 📋 **Quadro de trabalho.** Projetos, tarefas e passagens que atravessam as conversas. [Mais](docs/GUIA.pt-BR.md#projetos-tarefas-e-passagens)
- 🔍 **Explicável.** O `elo explain` mostra por que cada item foi enviado; o `elo stats` mostra o que foi de fato usado.

## Ligue o seu app

| App | Ligação | As regras chegam | Onde se configura | Configuração |
|---|---|:---:|---|---|
| Claude Code | Ganchos + MCP | Sozinhas | `~/.claude/settings.json`, `~/.claude.json` | `elo setup claude` |
| Claude (app de desktop) | MCP | Quando o agente pede | `claude_desktop_config.json` | Editar o arquivo |
| Codex CLI | Ganchos + MCP | Sozinhas | `~/.codex/hooks.json`, `~/.codex/config.toml` | `elo setup codex` |
| Codex (app de desktop, extensão do editor) | MCP | Quando o agente pede | `~/.codex/config.toml` (o mesmo do CLI) | `elo setup codex` |
| Gemini CLI | Ganchos + MCP | Sozinhas | `~/.gemini/settings.json` | `elo setup gemini` |
| Antigravity | MCP | Quando o agente pede | `~/.gemini/config/mcp_config.json` | Editar o arquivo |
| GitHub Copilot CLI | Ganchos + MCP | Sozinhas | `~/.copilot/hooks/elo.json`, `.vscode/mcp.json` | `elo setup copilot` |
| VS Code | MCP | Quando o agente pede | `mcp.json` na pasta de usuário do VS Code | `elo setup vscode` |
| Cursor | Ganchos + MCP | Sozinhas | `~/.cursor/hooks.json`, `~/.cursor/mcp.json` | `elo setup cursor` |
| Orca | Pelos agentes que ele roda | Sozinhas | Os arquivos de cada agente | Configurar cada agente |
| Windsurf · Zed · JetBrains | MCP | Quando o agente pede | Mostrado pelo `elo setup` | `elo setup windsurf` / `zed` / `jetbrains` |
| Grok Build (terminal) | MCP | Quando o agente pede | Configuração de MCP do Grok Build | `grok mcp add` |
| Grok (site e app de celular) | ❌ Não suportado | — | — | — |

**Antes de qualquer um:** instale o ELO e rode `elo init` na sua pasta de trabalho ([Para começar](#para-começar)). O `elo setup <ferramenta>` não grava nada: ele mostra cada bloco com o arquivo onde ele vai, para você juntar. Reinicie o app depois de mudar a configuração.

**"Sozinhas" ou "quando o agente pede"?** Com ganchos, o ELO entrega ao agente as regras que valem antes de cada pedido e antes de cada arquivo que ele toca. Só com MCP, o próprio agente precisa chamar o ELO, então ponha esta linha nas instruções do projeto no app:

```text
No começo de cada tarefa, chame elo_recall com as palavras principais da tarefa e siga todas as leis que ele devolver.
```

<details>
<summary><b>Claude Code</b></summary>

```sh
elo setup claude
```

Ele mostra dois blocos. Junte o primeiro (ganchos) ao `~/.claude/settings.json` e o segundo (MCP) ao `~/.claude.json`, mantendo o que já existe. Abra uma sessão nova: a partir daí, todo pedido leva as regras que valem.

</details>
<details>
<summary><b>Claude (app de desktop)</b></summary>

Abra Settings → Developer → Edit Config, ou o arquivo direto:

- macOS: `~/Library/Application Support/Claude/claude_desktop_config.json`
- Windows: `%APPDATA%\Claude\claude_desktop_config.json`

Acrescente o ELO com o caminho completo do `elo` (descubra com `which elo`; o app não enxerga o `PATH` do terminal):

```json
{
  "mcpServers": {
    "elo": {
      "command": "/full/path/to/elo",
      "args": ["mcp", "--root", "/path/to/workspace"]
    }
  }
}
```

Reinicie o Claude. As ferramentas do ELO aparecem no menu de ferramentas de uma conversa nova.

</details>
<details>
<summary><b>Codex (CLI, app de desktop e extensão do editor)</b></summary>

```sh
elo setup codex
```

Junte o bloco de ganchos ao `~/.codex/hooks.json` (usado pelo Codex CLI) e o bloco de MCP ao `~/.codex/config.toml`. O app de desktop e a extensão do editor leem esse mesmo `config.toml`, então uma configuração serve aos três ([documentação de MCP do Codex](https://developers.openai.com/codex/mcp)):

```toml
[mcp_servers.elo]
command = "elo"
args = ["mcp", "--root", "/path/to/workspace"]
```

</details>
<details>
<summary><b>Gemini CLI</b></summary>

```sh
elo setup gemini
```

Junte o bloco mostrado (ganchos e MCP juntos) ao `~/.gemini/settings.json`.

</details>
<details>
<summary><b>Antigravity</b></summary>

No app: painel do agente → MCP Servers → Manage MCP Servers → View raw config. Ou edite `~/.gemini/config/mcp_config.json` (todos os projetos) ou `.agents/mcp_config.json` (um projeto) ([documentação de MCP do Antigravity](https://antigravity.google/docs/mcp)):

```json
{
  "mcpServers": {
    "elo": {
      "command": "/full/path/to/elo",
      "args": ["mcp", "--root", "/path/to/workspace"]
    }
  }
}
```

</details>
<details>
<summary><b>GitHub Copilot CLI</b></summary>

```sh
elo setup copilot
```

Salve o bloco de ganchos como `~/.copilot/hooks/elo.json` (ou `.github/hooks/elo.json` com `elo setup copilot --project`) e junte o bloco de MCP ao `.vscode/mcp.json`.

</details>
<details>
<summary><b>VS Code</b></summary>

```sh
elo setup vscode
```

Junte o bloco ao `mcp.json` da sua pasta de usuário do VS Code (o comando mostra o caminho; no macOS, `~/Library/Application Support/Code/User/mcp.json`), ou ao `.vscode/mcp.json` de um projeto. Repare que o VS Code usa `servers`, e não `mcpServers`:

```json
{
  "servers": {
    "elo": {
      "type": "stdio",
      "command": "elo",
      "args": ["mcp", "--root", "/path/to/workspace"]
    }
  }
}
```

</details>
<details>
<summary><b>Cursor</b></summary>

```sh
elo setup cursor
```

Junte o bloco de ganchos ao `~/.cursor/hooks.json` e o bloco de MCP ao `~/.cursor/mcp.json` (ou `.cursor/mcp.json` de um projeto). Com os ganchos, as regras chegam sozinhas.

</details>
<details>
<summary><b>Orca</b></summary>

O Orca roda Claude Code, Codex, Gemini CLI e Copilot nos próprios terminais, e cada agente continua lendo a própria configuração. Configure o ELO em cada agente que você usa lá (`elo setup claude`, `elo setup codex`, ...): ele funciona dentro do Orca sem passo extra.

</details>
<details>
<summary><b>Windsurf, Zed e JetBrains</b></summary>

```sh
elo setup windsurf    # ~/.config/devin/mcp_config.json (e o antigo ~/.codeium/windsurf/mcp_config.json)
elo setup zed         # ~/.config/zed/settings.json, em "context_servers"
elo setup jetbrains   # cole em Settings → Tools → AI Assistant → MCP
```

</details>
<details>
<summary><b>Grok Build (terminal)</b></summary>

Acrescente o ELO como servidor local (stdio) com `grok mcp add`: comando `elo`, argumentos `mcp --root /path/to/workspace` ([guia de MCP do Grok Build](https://docs.x.ai/build/features/mcp-servers)).

</details>
<details>
<summary><b>Grok (site e app de celular): por que não é suportado</b></summary>

Os conectores do Grok rodam nos servidores da xAI e só alcançam um servidor MCP publicado na internet ([documentação da xAI](https://docs.x.ai/grok/connectors/custom-mcp-tunneling)). O ELO roda só na sua máquina e não abre porta de rede, de propósito: expô-lo por um túnel deixaria a sua memória acessível de fora.

</details>

Mais opções de cada ferramenta (arquivos por projeto, exportação de regras, eventos dos ganchos): [Integrações](docs/INTEGRACOES.pt-BR.md).

## Comandos mais usados

| Tarefa | Comando |
|---|---|
| Guardar uma regra | `elo add rule --scope global --title "..." --body "..." --triggers a,b` |
| Guardar uma lei (só você pode) | `elo add law --as-user ...` |
| Buscar na memória | `elo recall "deploy"` |
| Ver por que algo foi enviado | `elo explain --last` |
| Ver quanto a memória poupou | `elo gain` |
| Indexar o código | `elo map sync` |
| Quem chama uma função | `elo map query --calls authenticate` |
| O que um diff toca | `elo map diff --base main` |
| Acompanhar uma tarefa | `elo task add --project api "Revisar login"` |
| Atualizar o ELO | `elo update` |

Todos os comandos e opções: [Guia](docs/GUIA.pt-BR.md).

## Privacidade e segurança

- **Nada sai da sua máquina.** Sem chamadas de rede, sem telemetria. Memória, índices e registros ficam em `.elo/`. A única exceção é o `elo update`, e só quando você o digita.
- **Só você escreve leis.** Leis exigem `--as-user`; o agente não consegue criá-las nem promovê-las.
- **O que o agente guarda fica em teste.** Entra como candidato e é recolhido se nunca for usado.
- **Segredos ficam fora dos registros.** Chaves e tokens são tirados dos pedidos antes de qualquer registro.

## Perguntas frequentes

**Substitui o `AGENTS.md` ou o `CLAUDE.md`?**
Pode alimentá-los: o `elo export` escreve as suas leis nos arquivos de regras de cada ferramenta. Além disso, o ELO entrega todo o resto na hora em que vale, em vez de tudo de uma vez.

**Funciona com quais modelos?**
Com qualquer um. O ELO conversa com a ferramenta de programação (ganchos e MCP), não com o modelo.

**Deixa o agente mais lento?**
O gancho do pedido costuma responder em dezenas de milissegundos, e o contexto que ele acrescenta é pequeno.

**E se o agente guardar algo errado?**
Entra como candidato, nunca como lei, e é recolhido quando não é usado. O `elo forget <id>` arquiva qualquer item.

## Documentação

| Documento | O que tem |
|---|---|
| [Guia](docs/GUIA.pt-BR.md) | Todos os recursos e comandos em detalhe |
| [Integrações](docs/INTEGRACOES.pt-BR.md) | MCP, ganchos e configuração de cada ferramenta |
| [Especificação](docs/SPEC.md) | Requisitos de projeto e limites (em inglês) |
| [Avaliação](docs/EVALUATION.md) | Como o ELO é medido (em inglês) |
| [Changelog](CHANGELOG.md) | O que mudou em cada versão (em inglês) |

## Contribuição

Issues e pull requests focados são bem-vindos. Rode `cargo fmt --check`, `cargo test` e `cargo clippy --all-targets -- -D warnings` antes de enviar. Detalhes em [Contribuição](docs/GUIA.pt-BR.md#contribuição).

## Licença

[FSL-1.1-ALv2](LICENSE): livre para usar, mudar e fazer fork, inclusive no trabalho; não para revender o ELO nem oferecer um serviço concorrente. Cada versão vira Apache 2.0 dois anos depois de lançada. Forks mantêm o [LICENSE](LICENSE) e o [NOTICE](NOTICE) e dão crédito a **ELO-DB-AI by anjoscd**. [Termos completos](docs/GUIA.pt-BR.md#licença-e-forks), inclusive licença comercial.
