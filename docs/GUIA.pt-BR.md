# ELO-DB-AI: guia

Tudo o que o ELO faz, em detalhe: memória, regras de entrega, travas, mapa de código, quadro de trabalho, manutenção e avaliação. Comece pelo [README](../README.pt-BR.md); ligar a sua ferramenta está em [Integrações](INTEGRACOES.pt-BR.md).

## Por que o ELO

**Por que usamos.** Um agente só segue a regra que ele enxerga na hora em que age. Colar todas as regras em todo pedido desperdiça contexto e esconde a que importa; deixar as regras de fora faz o agente repetir erros antigos. O ELO manda as poucas regras e decisões que valem para *este* pedido, *este* projeto e *este* arquivo, e lista o resto como ponteiros curtos. Num teste às cegas com pedidos reais, ele venceu a injeção de todas as regras em 74% dos casos decididos, enviando cerca de um quarto dos bytes (≈1,4 KB contra ≈5,4 KB por pedido).

**Tecnologias.**

| Parte | Tecnologia |
|---|---|
| Motor | Rust (um binário só, sem runtime) |
| Memória | SQLite com busca de texto FTS5 |
| Mapa de código | tree-sitter (quem chama quem, importações em JavaScript/TypeScript e Rust; impacto de um diff do git), mais o rust-analyzer quando instalado (chamadas de método em Rust) |
| Integração | servidor MCP (stdio) + adaptadores de ganchos para Claude Code, Codex, Gemini CLI, Cursor, GitHub Copilot |
| Opcional | embeddings estáticos locais (formato model2vec), desligados por padrão |

**Por que deixa a programação mais segura.**

- **Nada sai da sua máquina.** Sem chamadas de rede e sem telemetria; memória, índices e registros ficam em `.elo/`. A única exceção é o comando manual `elo update` (a partir da 0.2.0), que só roda quando você digita.
- **A regra certa antes do passo arriscado.** Regras presas a arquivos (migrations, scripts de publicação, configuração) chegam logo antes de o agente ler ou editar esses arquivos.
- **Travas em comandos perigosos.** Travas configuráveis registram, pedem confirmação ou barram a chamada (ex.: push forçado, publicação, apagar).
- **Só você escreve as leis.** Leis exigem `--as-user`; o agente não cria nem promove leis sozinho.
- **Sem contexto velho ou misturado.** Decisões superadas deixam de ser entregues, e itens de outro projeto chegam só como ponteiro.
- **Segredos fora dos registros.** Chaves e tokens são removidos dos pedidos antes de qualquer gravação.
- **Auditável.** `elo explain` e `elo stats` mostram por que cada item foi enviado e se foi usado.

## O problema

Agentes de código esquecem regras e decisões entre conversas. Carregar toda a memória em cada pedido consome contexto e pode trazer informações desatualizadas ou sem relação com o trabalho. Um sistema de memória útil precisa entregar a regra certa quando o agente está prestes a precisar dela, mantendo o restante disponível para consulta.

## O que o ELO faz

- **Memória persistente:** armazena itens `law`, `rule`, `decision`, `note` e `pitfall` em SQLite, com gatilhos por palavra e caminho, importância, histórico e escopos (`global`, `project:<nome>`, `link:<nome>`). Oferece busca, importação JSONL, substituição, expiração e arquivamento.
- **Contexto no pedido:** seleciona itens vigentes por escopo, gatilhos e pontuação, com orçamento de bytes, cotas por camada, deduplicação por sessão e ponteiros para contexto adicional. Notas e decisões têm limites próprios e aparecem como ponteiros por padrão, salvo quando sinais mais fortes justificam o texto completo.
- **Ganchos no momento do trabalho:** entrega contexto no pedido, um resumo do trabalho no início da sessão e regras presas ao arquivo antes de chamadas de ferramentas. Travas configuráveis podem registrar correspondências, pedir confirmação ou bloquear uma chamada.
- **Placar local de utilidade:** registra entregas, bytes, evidências automáticas de chamadas e respostas posteriores e relatos do agente sobre itens usados ou ignorados. Notas do dono são registros legados, não a medida de utilidade. Isso é um sinal de uso, não uma prova de que a regra foi seguida ou a tarefa deu certo.
- **Mapa de código:** indexa incrementalmente JavaScript e TypeScript (`.js`, `.jsx`, `.mjs`, `.cjs`, `.ts`, `.tsx`) com tree-sitter. Registra entidades, importações, chamadas, renderização JSX, callbacks e reexportações; consulta quem chama quem, importadores e impacto transitivo. Relatórios de referências distinguem resultados resolvidos e não resolvidos e informam arquivos desatualizados. Rust (`.rs`) também é indexado: funções, métodos de blocos `impl` e `trait` (declarações incluídas), tipos, chamadas, caminhos de `use` e declarações `mod`. Uma chamada só é ligada quando a linguagem torna o alvo certo, dentro do mesmo alvo do cargo (a biblioteca com o binário principal, cada `src/bin/x`, `tests/x`, `examples/x`, `benches/x`): `f()` a uma função de topo do mesmo arquivo, a uma que um `use` nomeia ou que um `use` com `*` traz, a menos que um parâmetro ou qualquer variável local chamada `f` a esconda (`let`, closures, `for`, `if let`, `while let`, `match`); `modulo::f()` quando cada passo do módulo existe e é declarado com `mod` pelo módulo-pai (`crate::`, `self::`, `super::`, o nome do pacote, um módulo filho ou um módulo trazido por `use`; `crate::` parte da raiz do crate cuja árvore de `mod` inclui o arquivo, e é desconhecido quando `lib.rs` e `main.rs` o incluem); um arquivo que nenhum `mod` declara não é compilado e não ganha ligações; `Tipo::m()` quando o próprio tipo é achado (no mesmo arquivo, por um `use`, inclusive com apelido, ou no caminho do módulo) e é definido uma vez no alvo dele com um só método desse nome ali; `Self::m()` e `self.m()` do mesmo jeito para o tipo do `impl`. Com o rust-analyzer instalado, o `elo map sync` liga também o que sobrou, inclusive `valor.m()`, sem rede e com cache por projeto. O resto aparece como não resolvido, nunca adivinhado. `elo map diff [--base REV] [--depth N] [--json]` lista as funções, métodos e tipos que um diff do git toca (mudados, novos ou removidos) e quem os chama, para pedidos de revisão; rode dentro do repositório, inclusive numa cópia de trabalho (usa o mapa da cópia principal).

`elo map diff` também lista memórias ativas relacionadas, indicando o arquivo ou símbolo entre crases que casou (até 20 no texto, todas no JSON). A leitura não altera o banco; um banco indisponível é informado sem interromper o diff.
- **Quadro de trabalho:** acompanha projetos, tarefas, dependências, marcos e passagens entre conversas. Trabalho aberto sem atividade pode aparecer como adiado.
- **Receitas e manutenção:** guarda procedimentos reutilizáveis como notas com gatilhos; propõe consolidação da memória e aplica as alterações suportadas com backup.
- **Avaliação:** executa um benchmark local com rótulos e reproduz logs locais de pedidos com saída agregada.

## Princípios

- **Armazenamento e processamento locais.** O ELO não faz chamadas de rede nem tem telemetria. Memória, índices, estado de sessão e logs ficam em `.elo/`. A saída dos ganchos é entregue ao Claude Code; o tratamento desse contexto pelo aplicativo é separado do processamento local do ELO.
- **Orçamentos explícitos de contexto.** A seleção por pedido usa `workspace.budget_bytes` em `elo.toml`; notas/decisões, regras por arquivo e resumos de sessão também têm limites. Bytes medem o tamanho da saída, não o consumo exato de tokens.
- **Leis sob controle do usuário.** Criar ou importar leis exige `--as-user`; a promoção aceita apenas itens de origem do usuário. A gravação de leis valida limites de tamanho e orçamento. A manutenção informa leis duplicadas para revisão manual.
- **Comportamento verificável.** `elo explain`, `elo stats` e logs locais mostram seleção e uso. Referências de código não resolvidas permanecem visíveis.

## Instalação

O ELO é um programa em Rust. Instale o Rust (que já traz o Cargo) pelo [rustup.rs](https://rustup.rs) e depois instale o ELO:

```sh
# direto do GitHub
cargo install --git https://github.com/anjoscd/elo-db-ai --locked

# ou de uma cópia local
cargo install --path . --locked
```

Isso coloca o `elo` em `~/.cargo/bin`, que o rustup já põe no seu `PATH`. Na pasta de trabalho que deseja gerenciar, execute:

```sh
elo init
elo doctor
```

`elo init` cria `.elo/` e um `elo.toml` com padrões e projetos descobertos, preservando uma configuração existente. Execute os comandos da pasta de trabalho na raiz dela. Os ganchos localizam essa raiz pelo `cwd` do evento.

## Atualização

O ELO nunca se atualiza sozinho, executa atualizações em ganchos ou dispara atualizações pelo servidor MCP. Para atualizar o binário `elo` manualmente:

```sh
# consulta a versão atual e a mais nova sem baixar nada
elo update --check

# instala o release mais recente para a sua plataforma
elo update

# instala um release específico
elo update --version 0.2.0
```

O comando usa o `curl` do sistema (com `--fail --location --proto =https --tlsv1.2`) para baixar o arquivo da release correspondente e o seu `SHA256SUMS`, verifica o digest SHA-256, extrai o binário `elo` e substitui atomicamente o binário atual, mantendo o anterior como `elo.old`.

## Uso

### Memória e consulta

```sh
elo add rule --scope global --id rule-tests \
  --title "Testar alterações" --body "Execute os testes relevantes após mudar o comportamento." \
  --triggers testes,testar
elo add law --scope global --id law-secrets --as-user \
  --title "Proteger segredos" --body "Nunca inclua credenciais em commits." \
  --triggers credenciais,segredos
elo recall "testes"
elo context global testes --budget 3000
elo explain rule-tests
elo explain --last
elo good rule-tests
elo stats --by kind
elo gain --since 7d
```

`elo bad <id>` registra feedback negativo. `elo supersede <antigo> <novo>` liga uma decisão ou nota à sua substituta; `elo recall <consulta> --history` inclui itens inativos. `elo forget <id>` arquiva o item e preserva seu registro.

`elo forget <id>` recusa somente quando um antecessor direto não está arquivado e sugere `elo forget --chain <id>`. Use `--chain` para arquivar o item escolhido e todos os antecessores transitivos em uma transação, inclusive os alcançados através de itens arquivados. Ciclos terminam com segurança; os sucessores não mudam. Cada id recém-arquivado aparece em uma linha, seguido do total. Com `--chain`, um alvo já arquivado é aceito (zero alterações se toda a cadeia estiver arquivada); um alvo inexistente gera erro. Os registros e vínculos de substituição são preservados.

O `elo add` salva primeiro e depois avisa até três itens ativos com título e corpo parecidos (ou corpo idêntico), para você substituir ou esquecer o duplicado; nada é mudado sozinho. O `elo recall` e o `elo map query --contains` entendem identificadores: `paymentRetry`, `payment_retry` e `PaymentRetry` acham um ao outro. O `elo recall` lista primeiro os itens que têm todas as palavras; quando eles não chegam ao limite, vêm depois os que têm só algumas, marcados `(some words)` (`partial: true` no JSON), para que uma pergunta em linguagem comum ainda ache o item. Palavras de pergunta e de ligação, como `what` ou `para`, nunca trazem sozinhas um resultado parcial. Desde a 0.3.16, `doctors` também acha `doctor`, itens com mais palavras diferentes da pergunta sobem, e uma pergunta que cita um tempo (`semana passada`, `em março`, `há 3 dias`, `last week`) prefere os itens gravados naquela época, no calendário local; `elo recall "o que mudou ontem"` lista os itens de ontem, marcados `(by date)`.

Corpos longos que não são lei chegam ao agente em camadas: o gancho manda o título e a frase de abertura com o comando que abre o resto (`… (full: elo context <escopo> --ids <id>)`); leis não recebem esse resumo. `[hook] full_max_bytes` no `elo.toml` define o limite (padrão 360 bytes; 0 manda todo corpo inteiro). O `elo gain` mostra, num período (padrão 7 dias), os bytes entregues, os bytes poupados por ponteiros e resumos (resumo aberto não poupou nada) e o que foi usado; o histórico que ele não consegue provar aparece como não medido, nunca estimado.

`[hook] law_titles_on_repeat = true` envia leis inalteradas pelo título nas repetições do pre-tool na sessão; false sempre envia o corpo inteiro. Compaction/session-start (exceto retomadas preservadas) restaura a entrega inteira; pedidos reais pulam leis já servidas em silêncio. `[hook] pointer_min_score = 0.7` filtra ponteiros de nota baixa (zero mantém a política anterior).

`[hook] keep_state_on_resume = true` (padrão) preserva o estado de entrega da sessão quando session-start recebe `source: "resume"`, sem diferenciar maiúsculas. Use false para restaurar o comportamento anterior. Startup, clear, compact, fonte ausente e fonte desconhecida continuam limpando o estado; o evento compaction mantém seu comportamento. Blocos de trabalho e passagens continuam sendo processados no session-start.

`elo gain` inclui a quantidade de leis entregues pelo título no pre-tool e os bytes poupados como parcela separada do total. O JSON expõe `law_title_items` e `law_title_saved_bytes`; `--since` também filtra esses registros. A economia compara os bytes das linhas renderizadas inteira e de título, podendo ser negativa para corpos muito curtos. O esquema 8 adiciona esse histórico (títulos entregues antes não foram registrados, então um banco ainda no esquema 7 mostra zero); falhas de gravação nunca bloqueiam a resposta do gancho.

O ranking dos pedidos reais aceita `[ranking] use_bonus = 0.05`, `unused_penalty = 0.05` e `recent_bonus = 0.03`; zerar os três restaura o ranking anterior. `elo explain <id>` mostra os ajustes atuais; leis, elegibilidade, abstenção e benchmarks permanecem iguais.

`[hook] max_full_laws = 6` (desde a 0.3.17) limita as leis entregues inteiras só por palavra-chave num pedido real; leis marcadas como always ou ligadas a um arquivo tocado nunca ficam de fora. A de casamento mais forte vem primeiro (uma palavra-chave que muitos itens têm pesa menos). As demais saem numa linha, `+N laws held back on <escopo> (id: título, …) → elo context <escopo> --ids …`, e continuam sem entrega, então voltam inteiras num pedido seguinte que as cite. Quando quatro ou mais leis saem inteiras, uma última linha repete os títulos das duas primeiras (`Above all: …`). Leis always ou com importância 0,95 ou mais levam a marca `law · critical`. Zero desliga o limite; os benchmarks mantêm a política anterior.

`[hook] generic_words = ["site", "plano"]` (desde a 0.3.18, vazia de fábrica) lista as palavras comuns demais no seu workspace para dizer do que o pedido trata. Uma lei trazida só por uma delas sai com o título, na mesma linha `laws held back`, uma vez por sessão, e não ocupa lugar entre as leis inteiras. Uma lei always ou ligada a um arquivo tocado continua saindo inteira, e uma lei que casa com uma segunda palavra-chave é tratada como antes, dentro do `max_full_laws`. Maiúsculas e acentos não contam. Escolha palavras que você vê trazendo leis sem relação com o pedido; uma palavra que muitas leis têm nem sempre é genérica ("publicar" pode trazer exatamente as certas).

Desde a 0.3.17, `elo add --paths a,b` define gatilhos por arquivo, e três palavras de evento vão em `--triggers`. `on:fail` entrega o item inteiro quando um comando ou teste falha (o evento de falha do agente, ou saídas como `test result: FAILED`, `panicked at`, `error[E…`), uma vez por sessão. `on:AAAA-MM-DD` entrega a partir desse dia, como se fosse always. `on:once` cria uma intenção: com `--paths`, é entregue inteira na primeira vez que o agente toca o arquivo e depois vence (não vale para leis nem regras). Palavras de evento nunca casam com palavras do pedido; `on:` desconhecido é recusado. No Claude Code, rode `elo setup` de novo para incluir o gancho `PostToolUseFailure`.

`elo add --triggers` define palavras-chave. Para fornecer `always`, importe JSONL. Por exemplo, salve esta linha como `memory.jsonl`:

```json
{"id":"rule-auth","kind":"rule","scope":"global","title":"Verificações de autenticação","body":"Valide as permissões antes de alterar dados da conta.","keywords":["autenticação"],"paths":["src/auth/*"]}
```

```sh
elo import memory.jsonl --dry-run
elo import memory.jsonl
```

A correspondência por caminho aceita caminhos exatos e prefixos terminados em `*`. Palavras-chave com formato de arquivo, como `auth.ts`, também prendem o contexto anterior à ferramenta aos componentes correspondentes do caminho. Configure os escopos de projeto e vínculo em `elo.toml`; use `elo discover` para consultar projetos e worktrees detectados.

### Travas

Adicione uma trava a `elo.toml`, por exemplo:

```toml
[[guard]]
id = "confirm-push"
tool = "Bash"
field = "command"
all = ["git push"]
action = "ask"
message = "Confirme antes de enviar as alterações."
enforce = false
```

As correspondências ficam em `.elo/shadow/guards.jsonl`. Defina `enforce = true` com um gancho `PreToolUse` em modo live para retornar `ask` ou `deny`, conforme `action`. O campo opcional `law` referencia um item de memória na mensagem. As travas são configuradas explicitamente; o ELO não converte leis em texto em verificações automáticas.

### Mapa de código

Execute em uma pasta de trabalho com arquivos de código suportados:

```sh
elo map sync
elo map query --contains authenticate
elo map query --calls authenticate
elo map query --callees authenticate
elo map query --imports src/auth.ts
elo map query --impact authenticate --depth 3 --json
elo map diff --base main
```

A sincronização pula pastas de build e cache (`node_modules`, `target`, `dist`, ...), pastas ocultas (menos `.storybook`, `.vitepress`, `.vuepress`, `.docusaurus`, `.github`) e cópias de trabalho do git (arquivo `.git` que aponta para `.git/worktrees/`), porque são cópias de código indexado em outro lugar; submódulos são indexados. Para indexar uma pasta pulada, passe-a em `--target`: ela continua no mapa nas sincronizações completas seguintes e o gancho a mantém atualizada. Use `elo map sync --target src` para indexar uma subpasta. As consultas leem o índice existente; execute sync novamente para atualizar arquivos desatualizados. A resolução é estática e pode deixar referências dinâmicas sem resolução.

### Projetos, tarefas e passagens

```sh
elo project add demo --path . --name "Demo"
elo milestone add --project demo release "Primeira versão"
elo task add --project demo "Revisar autenticação" --milestone release
elo task list --project demo
elo handoff new --project demo --title "Revisão da autenticação" \
  --body "Permissões revisadas; adicionar testes de regressão na próxima conversa."
elo handoff list --project demo
```

Use os IDs retornados com `elo task update <id> --status in_progress`, `elo task add --project demo "Continuação" --blocked-by <id>` e `elo task done <id>`. Consulte e encerre passagens com `elo handoff show <id>` e `elo handoff close <id>`. O cadastro no quadro é separado da configuração de escopos de memória em `elo.toml`.

### Receitas e manutenção

```sh
elo recipe add "Verificar uma alteração" \
  --step "Execute os testes relevantes." \
  --step "Revise o diff em busca de alterações não intencionais." \
  --keywords testes,revisão
elo recipe list
elo maintain
elo maintain --apply
elo maintain review                  # propostas feitas pelo agente
elo maintain review --apply 3,4      # aplica as escolhidas (lei só com id explícito)
elo maintain review --apply-nonlaw   # aplica todas as pendentes, menos leis
elo shadow calibrate                 # faixas de pontuação x uso observado, para calibrar a abstenção
```

Receitas exigem pelo menos dois passos e são armazenadas como notas globais. As opções acima usam os nomes em inglês; os nomes anteriores em português continuam funcionando como aliases.

`elo maintain` mostra um plano. Ele também lista itens ativos que citam um arquivo de código que sumiu do mapa e do disco (só caminhos com pasta e extensão que o mapa lê; nomes de função não são julgados), sem mudar nada. `--apply` primeiro faz backup do banco, depois tenta substituições válidas de duplicados, marca itens expirados e remove registros automáticos de uso antigos ou órfãos. Decisões, notas, leis e regras semelhantes são sugestões para revisão manual (`elo supersede` para decisões e notas, `elo forget` para leis e regras); leis duplicadas são informadas sem consolidação automática. Ele também aponta itens cujo próprio texto diz que substituem outro ("substitui", "replaces", "supersedes", "revoga", "revokes", sem "não", "not", "never" ou "nunca" logo antes, seguido em até 120 caracteres pelo id de um item mais antigo, ou por um trecho entre aspas do título ou id dele, ou de pelo menos 12 caracteres do texto; lei substitui lei ou regra, os outros tipos só o mesmo tipo, no mesmo escopo ou com um deles global) enquanto o antigo continua ativo e, à parte, itens que dizem ajustar outro ("ajusta", "corrige", "amends", "adjusts"), em que os dois continuam ativos. Nada disso é aplicado pelo `--apply`.

`elo maintain review` lista as propostas enviadas pelo agente via MCP. Cada uma foi validada no envio e é validada de novo antes de ser aplicada, numa única transação; só gatilhos ou escopo mudam, nunca título ou corpo. `elo shadow calibrate` lê o registro local da sombra, que anota se o seletor teria ficado em silêncio em cada pedido, e mostra, por faixa de pontuação, com que frequência algo foi usado e a proporção de relatos `ignored` do agente para itens entregues no mesmo evento (`n/a` sem relatos).

Nos prompts reais, decisões, regras e notas entregues completas em pelo menos `[workspace] demote_unused_min = 6` eventos distintos nos últimos `demote_unused_days = 14` dias passam a ponteiros quando não há uso automático nem relato `used` do agente nessa janela. Leis ficam isentas; mínimo `0` desliga a política. Quando as entregas completas saem da janela, os itens voltam a ser testados. `elo stats` e `elo explain <id>` mostram esse rebaixamento. A nota do dono não é a medida de uso; `demote_bad_min` permanece como configuração legada. Fixtures do benchmark mantêm a política anterior.

Itens gravados por um agente (`elo add` sem `--as-user`, ou a ferramenta MCP `elo_add`) são candidatos. Leis nunca são candidatas. Um candidato sai completo normalmente enquanto está em teste; depois de sair completo em `[workspace] candidate_sessions = 3` sessões distintas nos últimos `demote_unused_days` dias sem sinal de uso, ou se o dono o marcou com `elo bad`, ele passa a sair só como ponteiro até ser confirmado em 3 sessões: sessões com uso automático ou com relato `used` do agente, mais as notas `elo good` do dono, mais as sessões em que o agente abriu o item até 20 eventos depois de recebê-lo como ponteiro naquela sessão (`elo context <escopo> --ids <id>` como o próprio comando do terminal, não como texto, comentário ou argumento de outro comando, ou a ferramenta `elo_context` com lista `ids`; o `elo explain` não mostra o texto do item e não conta). A abertura só conta quando a saída da ferramenta mostra o começo do texto do item (os primeiros 30 caracteres) e a chamada cita no máximo três ids, e nunca conta para item que o dono marcou com `elo bad`: esse continua precisando de uso real, relato `used` do agente ou `elo good`. As linhas de ponteiro do uso real agora trazem os ids a abrir; `elo stats` mostra quantos dos ponteiros entregues no período foram abertos. Depois de um `elo bad`, só conta o que vier depois (uso de um segundo posterior, notas gravadas depois dele). Um candidato retido só por falta de uso volta a ser testado quando os testes falhos saem da janela; um contrariado espera as confirmações. Um caminho de gatilho tocado ainda o entrega completo, e `0` desliga os candidatos. `elo explain <id>` mostra o estado do candidato e `elo stats` conta os itens de agente, confirmados e retidos. Itens gravados com `--as-user` não mudam.

Itens que não são lei só vão completos com nota de pelo menos `[workspace] full_min_score = 0.6`, ou quando o agente está mexendo num dos seus caminhos de gatilho; fora isso vão como ponteiro. Decisões também precisam de um casamento específico no pedido atual: duas palavras-chave distintas (palavras funcionais como "porque" não contam), ou uma palavra única, rara entre os itens, que pareça nome (escrita com maiúscula no meio da frase pelo menos tantas vezes quanto em minúscula no banco, fora de código, ou com número ou hífen). Um item global com casamento específico recebe a proximidade de outro projeto, então decisões e regras globais podem ir completas (no máximo duas por pedido). Notas só entram por caminho de gatilho tocado; fora isso use `elo recall` ou `elo context`. No máximo três ponteiros por pedido, cada item uma vez por sessão. Um nome que você escreve em pelo menos 1,4% dos seus pedidos (contado localmente, só palavras, depois de 500 pedidos, com a sombra ligada) precisa de uma segunda palavra-chave para trazer um item global. Aumente o valor para menos ruído ou diminua para mais itens completos. Cada entrega registra o motivo (`prompt` ou `path`): mexer num caminho de gatilho só conta como uso depois de uma entrega pelo pedido, e entregas pelo caminho nunca contam para o rebaixamento por desuso.

Defina `[workspace] abstain_below = 0.6` para suprimir contexto não-lei quando a maior nota dos candidatos não-lei disparados pelo pedido (excluindo itens com arquivo tocado) ficar abaixo do limiar em pedidos reais. O padrão é `0.0` (desligado); leis mantêm suas regras habituais, itens com arquivo tocado e o quadro de trabalho continuam disponíveis, inclusive ponteiros de arquivos tocados; os demais ponteiros e avisos de omissão são suprimidos. A seleção de reserva para pedidos sem palavras ou só com imagem não passa pelo portão. A entrega pre-tool-use e os benchmarks não mudam. Calibre o limiar com `elo shadow calibrate`: a sombra usa a mesma nota e comparação, sem heurística de diferença entre notas, com `workspace.abstain_below` quando positivo ou `shadow.abstain_min_score` caso contrário; a sombra registra a decisão efetiva em `abstained` e `elo stats` mostra a porcentagem de pedidos com abstenção quando habilitada.


## Avaliação

A partir do repositório do ELO:

```sh
elo bench --split test
elo bench --split dev --json /tmp/elo-bench.json
```

O benchmark compara o seletor do ELO com nenhuma injeção e com um seletor de referência por palavra-chave, usando eventos rotulados, relógio fixo e ordenação por sessão. Ele informa:

- Taxas de itens proibidos e violações de escopo.
- Precisão de relevância e recuperação dos itens necessários: texto completo, acesso por ponteiros e dentro da sessão.
- Cobertura de leis e vazamento de itens substituídos/expirados.
- Bytes de saída em p50/p95 e acerto ao não injetar contexto.

São medidas de seleção de contexto, não resultados de sucesso em tarefas de código, economia de tokens ou latência. O [método de avaliação](EVALUATION.md) também descreve protocolos e metas mais amplos; nem todos estão implementados em `elo bench`.

Reproduza o log local de pedidos de uma pasta de trabalho com:

```sh
elo bench --replay .elo/shadow/log.jsonl
```

O replay lê a memória/configuração atual e os eventos registrados sem alterar o banco. Informa bytes agregados, itens completos por evento, saídas vazias e registros ausentes/inválidos. Pedidos truncados ou ocultados e eventos de ferramenta ausentes limitam a fidelidade; o replay não tem rótulos de relevância.

## Pesquisa

As [notas de pesquisa](RESEARCH.md) reúnem os trabalhos que orientam o projeto do ELO. A [especificação](SPEC.md) inclui requisitos de projeto e ideias adiadas; este guia descreve o comportamento implementado na CLI.

## Contribuição

Abra uma issue com um exemplo reproduzível ou envie um pull request focado. Não inclua memórias privadas nem logs da pasta de trabalho nos relatos. Para alterações de código, adicione testes relevantes e execute:

```sh
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
```

Para alterações no seletor, compare a saída do benchmark e explique o efeito. As contribuições devem ser originais ou compatíveis com a licença do projeto.

## Licença e forks

[Functional Source License 1.1, ALv2 Future License (FSL-1.1-ALv2)](../LICENSE). Em resumo:

- **Uso livre:** pessoas e empresas podem usar, modificar e fazer **fork** do ELO, inclusive no trabalho e dentro dos próprios produtos e projetos.
- **Proibido sem licença do autor:** oferecer o próprio ELO, ou um produto ou serviço que **concorra** com ele (por exemplo vendê-lo ou hospedá-lo como serviço pago). Para uma licença comercial, entre em contato com o autor pelas [issues do GitHub](https://github.com/anjoscd/elo-db-ai/issues).
- **Vira Apache 2.0:** cada versão passa a ser Apache License 2.0 dois anos depois de lançada.
- **Crédito obrigatório:** forks e cópias alteradas precisam manter os arquivos [LICENSE](../LICENSE) e [NOTICE](../NOTICE), dar o crédito a **ELO-DB-AI, de anjoscd** (https://github.com/anjoscd/elo-db-ai) e informar quais arquivos foram alterados.

## Medição de busca com LongMemEval

Baixe separadamente `longmemeval_s_cleaned.json` e `longmemeval_oracle.json` de
https://huggingface.co/datasets/xiaowu0162/longmemeval-cleaned e mantenha os arquivos
fora do repositório. A execução é local e não usa rede:

```sh
cargo build --release --offline
/caminho/para/elo bench --longmemeval /dados/longmemeval_s_cleaned.json --json /tmp/lme-s.json
/caminho/para/elo bench --longmemeval /dados/longmemeval_oracle.json --k 5 10 --limit 20
```

Execute em uma pasta temporária. Este modo não procura o banco do projeto: cria
um banco temporário por pergunta e o apaga ao terminar. Cada sessão vira uma nota
global com título neutro contendo a data e turnos em ordem (`role: content`).
Respostas e marcações de evidência não são indexadas. As datas das sessões definem
os timestamps; a data da pergunta define o relógio da busca. O motor é o mesmo de
`elo recall`: primeiro os itens com todas as palavras, depois os que têm só
algumas, com importância padrão e inserções em uma transação por pergunta.
Medição de referência (LongMemEval_S, 470 perguntas, cerca de 130 s em release):
recall_any@5 0,981, recall_all@5 0,875, ndcg@5 0,901; recall_any@10 0,989 (0.3.15:
0,970, 0,855, 0,894; 0,983). Com `ELO_LONGMEMEVAL_DUMP=<arquivo>`, grava uma linha JSON
por pergunta (pergunta, evidências, 10 primeiras sessões e suas datas) para analisar erros.

Perguntas `_abs` são excluídas antes de aplicar `--limit`. Os valores padrão de
`--k` são 5 e 10; aceita inteiros positivos separados por espaços ou vírgulas.
Tabela e JSON mostram contagem, tempo e médias por pergunta no total e por tipo:
`recall_any@k` exige alguma sessão de evidência, `recall_all@k` exige todas e
`ndcg@k` usa relevância binária e desconto logarítmico por posição. Busca vazia
recebe zero. IDs de sessão repetidos são deduplicados no ranking antes dos cortes. Evidências ausentes ou inconsistentes causam erro. Há progresso no
stderr a cada 50 perguntas. O tempo total inclui leitura; por tipo inclui
indexação, busca e remoção do banco temporário.

É uma medida de **BUSCA (retrieval recall), não acurácia de resposta**. Números
publicados de sistemas de memória costumam medir acurácia de resposta com um
modelo juiz e não são diretamente comparáveis. O arquivo oracle tem outro
conjunto de candidatos e deve ser relatado separadamente. Sem `--longmemeval`,
o benchmark existente mantém seu comportamento.
