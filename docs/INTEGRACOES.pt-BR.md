# ELO-DB-AI: integrações

Como ligar o ELO ao seu editor ou ferramenta de programação: o servidor MCP, os ganchos e a exportação das leis para os arquivos de regras de cada ferramenta. Comece pelo [README](../README.pt-BR.md); o comportamento completo está no [Guia](GUIA.pt-BR.md).

## Usar em qualquer IDE (MCP)

O servidor fala MCP 2026-07-28 e as versões legadas 2025-11-25, 2025-06-18, 2025-03-26 e 2024-11-05.

Execute `elo mcp` para expor o ELO por MCP stdio a clientes compatíveis, independentemente do modelo. Primeiro execute `elo init` no workspace e coloque `elo` no `PATH` do cliente. O servidor encontra o ancestral mais próximo com `.elo/`; use `--root` quando o cliente iniciar em outro diretório. Mescle a configuração abaixo às opções existentes e substitua `/path/to/workspace` pelo caminho absoluto do workspace.

**VS Code — `.vscode/mcp.json`**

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

**Cursor — `.cursor/mcp.json`**

```json
{
  "mcpServers": {
    "elo": {
      "command": "elo",
      "args": ["mcp", "--root", "/path/to/workspace"]
    }
  }
}
```

**Codex CLI — `~/.codex/config.toml`**

```toml
[mcp_servers.elo]
command = "elo"
args = ["mcp", "--root", "/path/to/workspace"]
```

**Gemini CLI — `.gemini/settings.json`**

```json
{
  "mcpServers": {
    "elo": {
      "command": "elo",
      "args": ["mcp", "--root", "/path/to/workspace"]
    }
  }
}
```

Ferramentas: `elo_recall` busca memórias; `elo_context` lê um escopo ou assunto; `elo_add` grava texto (tipo padrão `note`, escopo `global`, `keywords` e `paths` opcionais); `elo_explain` explica um item; `elo_map` consulta o mapa de código; `elo_feedback` permite ao agente informar quais ids entregues ele usou ou ignorou (`used` impede o rebaixamento por desuso na janela configurada; só aceita ids entregues na mesma sessão); `elo_maintain_catalog` e `elo_maintain_propose` permitem ao agente sugerir manutenção (caminhos, "sempre", escopo, junções), validada e pendente até você revisar. As gravações têm origem de agente, portanto leis são recusadas. Execute `elo map sync` antes de consultar o mapa. Outros clientes MCP stdio usam o mesmo comando e argumentos; a disponibilidade das ferramentas também depende do suporte MCP do cliente.

### Ganchos do Claude Code

Mescle este bloco `hooks` em `~/.claude/settings.json`, preservando as configurações e os ganchos existentes:

```json
{
  "hooks": {
    "UserPromptSubmit": [
      { "hooks": [{ "type": "command", "command": "elo hook user-prompt-submit --live" }] }
    ],
    "SessionStart": [
      { "hooks": [{ "type": "command", "command": "elo hook session-start --live" }] }
    ],
    "PreToolUse": [
      { "matcher": "*", "hooks": [{ "type": "command", "command": "elo hook pre-tool-use --live" }] }
    ],
    "PostToolUse": [
      { "matcher": "*", "hooks": [{ "type": "command", "command": "elo hook post-tool-use --live" }] }
    ]
  }
}
```

| Evento | Comportamento |
|---|---|
| `UserPromptSubmit` | Seleciona a memória e retorna contexto; registra a seleção localmente. |
| `SessionStart` | Reinicia o estado de entrega e retorna passagens abertas e tarefas em andamento/bloqueadas do projeto ativo no quadro, quando disponíveis. |
| `PreToolUse` | Verifica travas e entrega itens presos ao arquivo que a ferramenta está prestes a tocar. |
| `PostToolUse` | Atualiza o estado da sessão e as evidências automáticas de uso; não emite contexto. |

Use `--shadow` no lugar de `--live` para processar eventos sem retornar contexto ou decisões de permissão. Sem essas opções, os ganchos não fazem nada. Erros dos ganchos são tratados silenciosamente e encerram com sucesso; travas são verificações lexicais, não um ambiente de isolamento de segurança.

Os logs em `.elo/shadow/log.jsonl` contêm o contexto selecionado e o texto truncado dos pedidos. Pedidos com sinais de credenciais são ocultados por heurística, sem garantia de remover todos os segredos. Mantenha `.elo/` privado e fora do controle de versão.

## Outras ferramentas de programação

| Ferramenta | Ganchos | MCP (`elo mcp`) | Regras exportadas |
| --- | --- | --- | --- |
| Claude Code | Sim (formato padrão) | Sim | AGENTS.md |
| Codex | Sim | Sim | AGENTS.md |
| Gemini CLI | Sim | Sim | GEMINI.md |
| Cursor | Sim | Sim | .cursor/rules/*.mdc + AGENTS.md |
| Copilot CLI / agente | Sim | Sim | .github/copilot-instructions.md, .github/instructions/*.instructions.md + AGENTS.md |
| VS Code | — | Sim | Formato Copilot |
| Windsurf | — | Sim | .devin/rules/*.md + AGENTS.md |
| Cline | — | — | .clinerules/*.md + AGENTS.md |
| Zed / JetBrains | — | Sim | AGENTS.md (carregar manualmente se necessário) |

```sh
elo setup codex                 # imprime caminhos e trechos de configuração
elo setup cursor --project     # configuração do projeto; não grava arquivos
elo hook BeforeAgent --live --format gemini
elo export --format todos --dry-run
elo export --format cursor --output . --scope project:api
```

`elo hook --format claude|codex|gemini|cursor|copilot` aceita os eventos nativos e os nomes atuais em kebab-case. Eventos desconhecidos terminam sem saída. O Gemini recebe somente JSON; BeforeTool não injeta contexto. beforeSubmitPrompt do Cursor responde `{"continue":true}`; userPromptSubmitted do Copilot fica sem saída. Ambos registram o pedido e adiam seu contexto para postToolUse, mostrando o bloco de trabalho uma vez por projeto na sessão. SessionStart pode mostrá-lo antes. apply_patch do Codex e write_file/replace do Gemini atualizam um mapa existente; o Cursor usa afterFileEdit.

As travas continuam em modo sombra, salvo configuração com `enforce = true`. Negações usam o protocolo da ferramenta; Claude e Codex terminam com código 0 e JSON `hookSpecificOutput.permissionDecision: "deny"`. Ambos preservam `ask`; os demais formatos não o convertem em negação.

`elo setup` imprime os ganchos e a configuração MCP, com o caminho de destino no topo de cada trecho. Mescle os trechos com sua configuração existente. Ganchos do Copilot usam `~/.copilot/hooks/elo.json`, ou `.github/hooks/elo.json` com `--project`; no JetBrains, cole o JSON na tela de configuração MCP. Os trechos MCP pressupõem uma versão do ELO que forneça `elo mcp`; setup não implementa nem inicia o servidor.

`elo export --format agents|cursor|copilot|windsurf|windsurf-legacy|cline|gemini|todos` exporta leis ativas e não expiradas. O padrão é `agents`, a pasta padrão é o diretório atual e `--scope` compara o escopo armazenado exatamente. Leis always/de palavra-chave entram em AGENTS.md (e GEMINI.md no formato Gemini); as condições de palavras-chave permanecem como texto. Leis por caminho usam regras nativas, incluindo `pasta/migrations*` e `pasta/migrations*/**` para prefixos ELO. Os formatos de regras nativas também geram AGENTS.md para palavras-chave; configure sua ferramenta para carregá-lo quando necessário.

Arquivos compartilhados preservam tudo fora de `<!-- elo:begin -->` / `<!-- elo:end -->`. Marcadores incompletos ou duplicados e links simbólicos interrompem a exportação sem alterar arquivos. Arquivos `elo-*` nas pastas de regras selecionadas pertencem ao ELO e podem ser regenerados ou removidos quando obsoletos; use outros nomes para regras próprias. O `elo.mdc` do Cursor também preserva texto fora dos marcadores. Uma exportação com escopo preserva arquivos nativos de leis ativas de outros escopos, mas substitui o bloco compartilhado pelo escopo selecionado. Repetir a exportação não muda o resultado; `--dry-run` lista gravações e remoções sem executá-las.

Windsurf / Devin Desktop: `elo setup windsurf` mostra o MCP global atual em `~/.config/devin/mcp_config.json` e o legado em `~/.codeium/windsurf/mcp_config.json`, inclusive com `--project`. `elo export --format windsurf` grava em `.devin/rules`; use `--format windsurf-legacy` para `.windsurf/rules`. `todos` seleciona apenas o formato atual. Se `.clinerules` já for arquivo, recebe um bloco com marcadores; caso contrário, a exportação usa a pasta `.clinerules/`. A verificação de links limita-se à pasta de saída e seus descendentes, sem verificar ancestrais do sistema.
