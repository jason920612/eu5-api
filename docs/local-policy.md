# EU5 本機決策模型

`python scripts/eu5_event_reactor.py --brain local` 會載入 [模型權重](../models/eu5_policy.json)，推論只用 Python 標準函式庫。這是以 EU5 數值和既有行動為輸入、輸出的專用模型，不會讀懂自由文字或評估任意事件敘事。它不會在低信心時轉呼叫雲端。遊戲仍由本機 API 和原生自動化系統操作。

## 先離線試算

在儲存庫根目錄執行以下 PowerShell。這段只會寫入暫存的決策日誌，不會接觸遊戲。

```powershell
@'
import json, os, tempfile
from scripts.eu5_local_brain import decide_local
with tempfile.TemporaryDirectory() as tmp:
    os.environ["EU5_LOCAL_DECISION_LOG"] = os.path.join(tmp, "decisions.jsonl")
    state = dict(tag="TEY", date="1337.4.1", gold=14.17, income=-0.02,
                 pop=1273, locs=1, stab=30, levy_power=0)
    print(json.dumps(decide_local({"trigger_event":"monthly_pulse","overview":state}), indent=2))
'@ | python -B -
```

實機操作前先閱讀 [啟動方式與風險](../README.md#run-the-optional-reactor)。本機模式也會設定遊戲速度和原生自動化。建議用獨立的非鐵人存檔。若要禁止自動宣戰及殖民，請先在反應程式的資料目錄建立 `agent_directive.json`。

```json
{"auto_war":false,"auto_colonize":false,"experimental_actions":false}
```

- `suggested_actions` 是候選操作。`actions` 是允許送出的操作。實際結果請查 API 操作紀錄並重新讀取遊戲狀態。
- `experimental_actions` 必須是布林值 `true` 才會啟用策略模仿產生的內閣、社會價值及自動化變動。即使開啟，也不會嘗試填滿的內閣或超出上下限的社會價值。
- 預設仍會依國庫風險控制支出。當預測風險至少 0.65，會嘗試關閉補貼、建築與資源開發等五項自動化。風險降到 0.25 以下，且本次工作階段曾成功啟動節流時，只重新開啟 `rgo` 和 `buildings`。這些設定可能保留在存檔中。
- 彈窗會使本機反應程式暫停並產生 `pending_dialog.json`。請閱讀遊戲畫面，尤其是同時有多個視窗或選項缺少代號時。
- 每次推論會記錄模型版本、信心、國庫風險、放棄原因與本機延遲。模型決策紀錄的 `remote_tokens` 為 0。本機運算、遊戲模擬與記錄仍需電腦資源。

## 訓練和重現

僅訓練需要 NumPy。建議使用 Python 3.11 或以上和獨立的虛擬環境。

```powershell
python -m pip install "numpy>=1.24"
python scripts/train_eu5_policy.py --data .\data --output .\scratch\candidate.json
$env:EU5_LOCAL_MODEL = (Resolve-Path .\scratch\candidate.json).Path
```

輸入目錄需有 `eu5_state.db`、`ono_brain_decisions.jsonl`。若提供 `ono_event_log.jsonl`，有足夠連續月報和正負樣本時會一併訓練國庫模型。若候選檔沒有 `reserve`，預設本地模式不會根據預測調整開支。請保留原模型，先檢查候選檔的 `training`。移除環境變數可恢復使用內附模型。

資料以唯讀方式載入。每筆決策只能使用同遊戲日期、決策前 90 秒內最近完成的總覽，若紀錄有國家代號，必須一致。排除同國同日重複樣本、已滅國、測試、回退與本機模型自己的決策。至少需要 50 筆配對範例和各輸出類別群組的有效標記。只執行本機模式不會自行產生新的示範標記。訓練資料含私人遊戲紀錄，未隨模型發布。

## 內附權重的評估

策略模型使用 28 項特徵、20 個隱藏單元和四個輸出群組，共 937 個參數。訓練資料來自 ONO 與 TEY 的 528 筆歷史示範。依時間切分，前 422 筆用於訓練，後 106 筆全為 TEY。下表的準確率僅表示第一個動作類別與示範的一致程度，無法衡量國力或勝率。

| 評估方式 | 模型 | 同條件簡單基準 |
| --- | ---: | ---: |
| 直接模仿歷史決策 | 13.21% | 固定選訓練集最多的類別 12.26% |
| 不可用的內閣／越界操作重標為等待 | 11.32% | 每次等待 77.36% |
| 每 12 筆加入已發生的示範再訓練 | 66.04% | 重複上一筆已知類別 73.58% |

後段有 76 筆示範嘗試指派已無空位的內閣。策略預設只給建議。評估完成後以全部 528 筆重新訓練內附策略。缺乏其他國家、戰爭及長期局勢的獨立驗證。

國庫模型用 6 項數值和偏差項，共 7 個參數。預測接下來 6 個連續月報中是否至少一次國庫低於 1。訓練 2,266 筆，隔開 6 筆，再測試 568 筆，其中 45 筆為正例。相鄰月份的預測時間窗可以重疊。

| 方法 | 命中 | 誤報 | 漏報 | Brier 分數，越低越好 |
| --- | ---: | ---: | ---: | ---: |
| 風險至少 0.65 | 9 | 0 | 36 | 0.0482 |
| 只看目前國庫是否低於 1 | 14 | 5 | 31 | 0.0634 |

國庫預警只找到 20% 的正例。這是輔助訊號，仍可能漏掉資金危機。基準與模型使用同一段歷史，尚未證明節流動作能改善長期結果。
