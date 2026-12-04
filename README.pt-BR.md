<div align="center">

# ELO-DB-AI

**Memória para agentes de programação: a regra certa, na hora certa, na sua máquina.**

[![CI](https://github.com/anjoscd/elo-db-ai/actions/workflows/ci.yml/badge.svg)](https://github.com/anjoscd/elo-db-ai/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/anjoscd/elo-db-ai)](https://github.com/anjoscd/elo-db-ai/releases/latest)
[![Licença: FSL-1.1-ALv2](https://img.shields.io/badge/licen%C3%A7a-FSL--1.1--ALv2-blue)](LICENSE)

[Para começar](#para-começar) · [Como funciona](#como-funciona) · [Comandos](#comandos-mais-usados) · [Documentação](#documentação) · [English](README.md)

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

## Ferramentas suportadas

| Ferramenta | Ganchos | MCP | Exportação de regras |
|---|:---:|:---:|---|
| Claude Code | ✅ | ✅ | `AGENTS.md` |
| Codex | ✅ | ✅ | `AGENTS.md` |
| Gemini CLI | ✅ | ✅ | `GEMINI.md` |
| Cursor | ✅ | ✅ | `.cursor/rules/` |
| GitHub Copilot | ✅ | ✅ | `.github/copilot-instructions.md` |
| VS Code, Windsurf, Zed, JetBrains | — | ✅ | `AGENTS.md` e formatos próprios |

Os ganchos entregam o contexto sozinhos; o MCP deixa o agente consultar a memória por conta própria. Configuração de cada ferramenta: [Integrações](docs/INTEGRACOES.pt-BR.md).

## Comandos mais usados

| Tarefa | Comando |
|---|---|
| Guardar uma regra | `elo add rule --scope global --title "..." --body "..." --triggers a,b` |
| Guardar uma lei (só você pode) | `elo add law --as-user ...` |
| Buscar na memória | `elo recall "deploy"` |
| Ver por que algo foi enviado | `elo explain --last` |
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
