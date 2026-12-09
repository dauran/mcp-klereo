# Klereo Connect API notes

Klereo publishes no API documentation. What follows comes from reading the web app at `connect.klereo.fr` (its JavaScript and the requests it makes) and from other open-source clients (see the README's credits).

- ✅ seen on a real account, with the date;
- 📖 read in the web app's code, not exercised;
- 🔍 reported by other clients, not checked here.

Every example uses made-up values.

## Transport

- Base: `https://connect.klereo.fr/php/<Endpoint>.php`. ✅ 2026-12-09
- Every call is a `POST` with a form-encoded body (`application/x-www-form-urlencoded`), answered in JSON. ✅ 2026-12-09
- Authenticated calls carry `Authorization: Bearer <jwt>`. ✅ 2026-12-09
- Answers are an envelope, with HTTP 200 in both cases: 📖

  ```json
  {"status": "ok", "response": …}
  {"status": "error", "detail": "Some text, in French"}
  ```

- Known `detail` values:
  - `La connexion n'est plus valide`: the session token is no longer accepted; sign in again. 🔍
  - `Service indisponible!Maintenance du site en cours...`: outage, not a credential problem. 🔍
  - `Autre connexion en cours`: handled by the web app next to the previous one. When the server sends it is unknown. 📖
- Klereo's servers refresh a pool's data about every 10 minutes; other clients report a warning from Klereo against polling faster. 🔍 The web app itself reuses a pool's details for 600 s before asking again. 📖

## Sign-in: `GetJWT.php`

| Field | Value |
|---|---|
| `login` | account name |
| `password` | lowercase hex SHA-1 of the password |
| `version` | client version: the web app sends its build number with a `-W` suffix (`-A` in the Android app); third-party clients send their own tag, e.g. `393-J`, `100-HA` |
| `app` | `Web` or `App` for Klereo's own clients, `api` for the others |
| `remember` | web app only: the "remember me" checkbox |

📖 for the web app's fields. This server sends `version=100-MCP` and `app=api` with the account name: accepted. ✅ 2026-12-09

- The web app takes the token from the **`Authorization` response header** (`Bearer …`). 📖 Other clients read a `jwt` field in the body. 🔍 This server accepts either, and got one ✅ 2026-12-09 (which of the two was not recorded).
- The token is a JWT with the claims `iss`, `sub`, `dac`, `hac`, `ver`, `iat`, `exp`; `exp - iat` is 604 800 s (7 days). ✅ 2026-12-09
- Other clients report that signing in with the **e-mail address** succeeds but then lists no pool: use the account name. 🔍

## Access levels

`access` on a pool (`PRIV_*` in the web app): 📖

| Level | Name | |
|---|---|---|
| 0 | none | |
| 5 | read | |
| 10 | user | the usual pool owner ✅ 2026-12-09 |
| 16 | advanced user | |
| 20 | professional | |
| 22 | advanced professional | |
| 25 | sales | |
| 30 | after-sales | |
| 40 | engineering | |

Other clients report that the server refuses every command below 10 and the dosing outputs below 16. 🔍

## `GetIndex.php`: the account's pools

No field. ✅ 2026-12-09

`response` is a list, one entry per pool:

```json
{
  "idSystem": 4242, "poolNickname": "Pool", "access": 10,
  "Now": 1796800000, "lastPing": 20, "infosTime": 540, "suspended": 0,
  "RegulModes": {"PoolMode": 2, "TraitMode": 8, "pHMode": 1, "HeaterMode": 1},
  "PressionCapteur": -1, "EauCapteur": 16, "pHCapteur": 17, "TraitCapteur": 18,
  "probes": [{"index": 16, "type": 5, "status": 1, "filteredValue": 24.3, "filteredTime": 560,
              "directValue": 24.3, "directTime": 560, "updateTime": 540}],
  "alertCount": 0, "notifyCount": 0
}
```

Also present: `idLinked`, `device`, `idAddress`, `tabHW`, `pin`, `compta`, `affSW`, `tabSW`, `ProductIdx`, `isLowSalt`, `PumpType`, `FRelCount`. The envelope carries `morePool`, `alertConfigurationEnabled` and `unlockCodeEnabled` next to `response`.

- `idSystem` is the `poolID` of the other endpoints.
- `lastPing`, `infosTime`, `filteredTime`, `directTime`, `updateTime` look like ages in seconds. 🔍 (inferred from their size, not confirmed)
- `EauCapteur`, `pHCapteur`, `TraitCapteur`, `PressionCapteur`: the slot (`index`) of the probe the regulation uses for water temperature, pH, disinfection and filter pressure; `-1` when there is none.

`RegulModes` (constants of the web app): 📖

| Key | Values |
|---|---|
| `PoolMode` | 0 off, 1 eco, 2 normal, 3 monitoring, 4 wintering ✅, 5 swimming, 6 installation, 7 ignore |
| `TraitMode` | 0 none, 1 liquid chlorine, 2 / 3 / 6 / 8 salt electrolysis (different cells; 8 ✅), 4 active oxygen, 5 bromine, 7 ignore |
| `pHMode` | 0 none, 1 pH minus ✅, 2 pH plus, 7 ignore |
| `HeaterMode` | 0 none, 1 standard heater ✅, 2 Klereo heat pump, 3 heater without target, 4 Klereo heat pump (second generation) |

## `GetPoolDetails.php`: one pool in full

Fields: `poolID`, `lang` (`fr`…). ✅ 2026-12-09

`response` is a list with one entry. Besides what `GetIndex` gives:

- `params`: about 150 parameters of the regulation. Among them:
  - set points: `ConsigneEau` (°C; `-2000` when heating has no target), `ConsignePH`, `ConsigneRedox` (mV), `ConsigneChlore` (mg/L);
  - thresholds: `EauMin` / `EauMax`, `pHMin` / `pHMax`, `OrpMin` / `OrpMax`, `AirMin` / `AirMax`, `PressureMin` / `PressureMax`;
  - today's run times: `Filtration_TodayTime`, `PHMinus_TodayTime`, `ElectroChlore_TodayTime`, `Chauff_TodayTime`, `HybChl_TodayTime`, in seconds 🔍 (the unit is other clients' reading; the values seen are consistent with it);
  - `RegulModes` here is a bit field, not the object of `GetIndex`.
- `probes`: as in `GetIndex`, plus `seuilMin`, `seuilMax`, `calib1`…`calib3`.
- `outs`: `index`, `type`, `mode`, `status`, `realStatus`, `totalTime`, `offDelay`, `flags`, `map`, `cloneSrc`, `updateTime`, `recurMode`, `recurDate`.
- `plans`: the time slots (`index`, `plan`, `plan64`, `updateTime`). See [Time slots](#time-slots).
- `HorsGel` (frost protection), `PumpMaxSpeed`, `FilterSwitch`, `HybrideMode`, `IORename` (the user's names for inputs and outputs; shape not seen, it was empty).
- **Personal data**: `Address` (street, city, coordinates), `podSerial`, `register` (`pin`, installer id), `installDate`. Never passed on by this server.

✅ 2026-12-09 for the shape.

### Probes

`type` (`TYPE_CAPTEUR_*`): 0 technical room °C, 1 air °C, 2 water level %, 3 pH, 4 redox mV, 5 water °C, 6 filter pressure mbar, 7 TAC, 8 salt, 9 turbidity, 10 generic, 11 flow, 12 container level, 13 cover position, 14 chlorine mg/L, 15 unknown. 📖

Placeholders instead of a value: `-1000` not available ✅, `-2000` off, `-3000` ignored. 📖

`filteredValue` is what the regulation uses, `directValue` the raw reading. This server reports the filtered one and falls back on the direct one. What exactly the filter does (other clients say: valid only while the filtration runs) is 🔍.

Each probe has its own `filteredTime`: on a real pool they differed by a few minutes from one probe to the next, and were much older than `infosTime`. ✅ 2026-12-09

A water probe sits in the plumbing, not in the pool: in the history of a pool whose filtration runs a few hours a day, the water temperature steps up by several degrees when the pump starts and drifts back towards the technical room's temperature once it stops. ✅ 2026-12-09. Only the readings taken while the filtration runs are the pool's.

### Outputs

`index` (`SCHED_*`): 0 light, 1 filtration, 2 pH corrector, 3 disinfectant, 4 heating, 5–7 aux 1–3, 8 flocculant, 9 aux 4, 10–14 aux 5–9, 15 hybrid disinfectant. 📖

`mode` (`MODE_*`): 0 manual, 1 time slots, 2 timer (called "eco" for some outputs), 3 regulation, 4 clone of another output, 5 special, 6 test, 7 bad, 8 pulse. 📖

`status`: 0 off, anything else on. 📖 `realStatus` vs `status`: not understood. 🔍

## `GetHisto.php`: history

Fields: `poolID`, `from`, `to` (Unix seconds), then the series: `probeID1`, `probeID2`… (a probe's `index`), `outID1`… (an output's `index`), `paramName1`… (a key of `params`). ✅ 2026-12-09 with three probes and one parameter in one call.

`response` has one key per series, a list of points or `null`:

```json
{
  "_P16": [{"D": 1796790000, "K": 1, "V": 24.25}, {"D": 1796791300, "K": 0, "V": 24.3}],
  "_P17": null,
  "ConsigneEau": [{"D": 1796780000, "V": 27}]
}
```

- Probes are keyed `_P<index>`, outputs `_O<index>`, parameters by their name. ✅ 2026-12-09
- `D` is Unix seconds, `V` the value.
- `K` is 1 on the points taken **while the filtration runs**, 0 otherwise: over 24 h of a water probe, the `K = 1` points form the plateaus at the pool's temperature and the `K = 0` points the drift towards the technical room's in between. ✅ 2026-12-09. Whether probes outside the water circuit (air) carry a meaningful `K` was not looked at. 🔍
- Points are irregular: 64 in 24 h, 386 in 7 days for a water probe. ✅ 2026-12-09
- A container-level probe and a filter-pressure probe that both report a current value answered `null` over 48 h. ✅ 2026-12-09
- A parameter only has a point when it was written. ✅ 2026-12-09
- **Depth, with an access of 10: the last 7 days.** A window reaching further back, or lying entirely before, answers `null`: 8, 10, 14, 30, 90, 365 days back from now all did, as did single days 7 to 180 days old. ✅ 2026-12-09. The web app steps its charts by 1, 7 and 30 days, so higher access levels probably see more. 🔍
- On a pool in wintering mode, pH and redox probes, the filtration output and the cell's voltage and current all answered `null` over 24–48 h. Whether that is the season or the access level is open. 🔍
- The web app's chart parameters include `PmpRunningSpeed`, `PmpFlow`, `PmpWatts`, `PmpRPM`, `Elec_GramDone`, `CellVoltage`, `CellIntensity`, `TempC`, `TempR`, `FanSpeed`. 📖

## Time slots

Each entry of `plans` is one daily schedule: `index` says whose, `plan64` holds it in base64 (`plan` is the same bytes as the characters of a string, which the web app only uses when there is no `plan64`). ✅ 2026-12-09

`index` (`PLAN_*`): 0 light, 1 filtration, 2 hybrid disinfectant, 3 disinfectant, 4 flocculant, 5–13 aux 1–9, 16 heating forbidden, 17 filtration forbidden, 18 skimmer, 254 variable-speed pump, 255 automatic filtration (computed by the box). 📖 The web app maps an output to its plan through a table that was not read: only 0 and 1 are used here. Both were checked: the filtration's plan matched the hours the pump actually ran. ✅ 2026-12-09

Format, 12 bytes: 96 slots of 15 minutes from midnight, slot `i` being bit `i % 8` (least significant first) of byte `i / 8`. 09:00–12:00 is `00 00 00 00 f0 ff 00 00 00 00 00 00`. ✅ 2026-12-09 (decoding)

A variable-speed pump's plan is 36 bytes, three bits per slot (a speed). 📖 Not handled.

`SetPlages.php` writes one plan: `poolID`, `planIdx`, `slots` (the 12 bytes as 24 lowercase hex digits), `comMode=1`. It answers a `cmdID` like the other writes. ✅ 2026-12-09: a quarter of an hour was added to the filtration's plan and removed again; both commands ended `done` and the plan read back as sent.

## Writing

Three endpoints queue a command for the pool's box and answer `response: [{"cmdID": 77}]`: 📖

| Endpoint | Fields |
|---|---|
| `SetOut.php` | `poolID`, `outIdx`, `newMode`, `newState`, `comMode` (always `1`), and optionally `custFlags`, `otherFlags` |
| `SetParam.php` | `poolID`, `paramID` (a key of `params`), `newValue`, `comMode` |
| `SetAutoOff.php` | `poolID`, `outIdx`, `offDelay` (minutes), `comMode` |

Also in the web app, not used here: `SetSeuils`, `SetCalib`, `SetClock`, `SetAdvFct`, `SetClone`, `RenameIO`, `RenamePool`, `WaterFill`, `TraitHold`, `RazConso`.

### `SetOut`: what the web app sends

Each choice offered for an output is a pair `(mode, state)`; the web app sends `newMode = mode` and a `newState` worked out as follows: 📖

- manual off: `newMode=0`, `newState=0`; manual on: `newMode=0`, `newState=1`;
- time slots: `newMode=1`, `newState=2`;
- any other automatic mode: the choice's state is 15; it is sent as is for the filtration, and as `1` for every other output.

Choices offered to an access of 10: 📖

| Output | Choices |
|---|---|
| Filtration | manual off, manual on, time slots, regulation |
| Heating, standard heater | off (manual), regulation ("heats to the set point") |
| Heating, Klereo heat pump | off, regulation, timer, time slots |
| pH corrector | off, regulation, timer |
| Flocculant | off, timer |
| Auxiliaries A and B | off, on, timer |

The list for the light and the other auxiliaries was not read in full: off and on are certain, time slots are handled by the auxiliaries' mode code (`ModeAux`), which is why this server offers them. 🔍

`custFlags` and `otherFlags` are only sent with a timer's recurrence or a forced flag: this server never sends them.

Other clients describe `newMode` on the heating output of a Klereo heat pump as 0 off, 1 auto, 2 cooling, 3 heating, and `newState` as 0 off, 1 on, 2 auto. 🔍 This server follows the web app's code instead, and only offers off and regulation for heating.

Sent to a real pool by this server:

- `SetOut`, manual on then manual off on the light (`newMode=0`, `newState=1` then `0`): both commands ended `done` and the output read back in the mode asked for. ✅ 2026-12-09
- `SetPlages`: see [Time slots](#time-slots). ✅ 2026-12-09

Not yet: `SetOut` with time slots (`newState=2`) or regulation (`newState=15` or `1`), and `SetParam`. 🔍

### `WaitCommand.php`: how a command ended

Field: `cmdID`. The request is held until the box answers (the web app waits 30 s). `response` is one object with a `status`: 📖

With a bearer token alone, it answered `done` (9) for two commands in a row, and `GetPoolDetails` showed the change on the first read-back, a second later. ✅ 2026-12-09

| Status | Meaning |
|---|---|
| 0 | waiting |
| 1 | sent |
| 9 | done |
| 10 | error (no answer) |
| 11 | bad parameter |
| 12 | unknown command |
| 13 | not allowed |
| 15 | timeout |
| 16 | aborted |
| 17 | pool not connected |
| 18 | service unavailable |
| 19 | the box needs an update |

Other clients use `CommandStatus.php`, which answers at once with a list of recent commands. 🔍 The web app does not call it.

## Other read endpoints

`GetAlerts`, `GetActions` (history of alerts and of actions; announced as after-sales features), `GetNotes`, `GetInfos`, `GetAddresses`, `GetPoolAddress`, `GetEmailAbo`, `GetClients`, `GetSupervisors`, `GetProIndex`. 📖 None was called.
