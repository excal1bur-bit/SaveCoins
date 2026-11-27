using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Drawing;
using System.Globalization;
using System.IO;
using System.Threading;
using System.Windows.Forms;
using SaveCoins.Core;
using SaveCoins.Network;
using SaveCoins.WalletEngine;

namespace SaveCoins.WalletGui
{
    internal static class Program
    {
        [STAThread]
        private static void Main()
        {
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            Application.Run(new WalletForm());
        }
    }

    internal sealed class PromptForm : Form
    {
        private readonly TextBox _box = new TextBox();

        public string Value
        {
            get { return _box.Text.Trim(); }
        }

        public PromptForm(string title, string label, string defaultValue, bool password = false)
        {
            Text = title;
            FormBorderStyle = FormBorderStyle.FixedDialog;
            StartPosition = FormStartPosition.CenterParent;
            MaximizeBox = false;
            MinimizeBox = false;
            ClientSize = new Size(380, 110);

            Label text = new Label();
            text.Text = label;
            text.Location = new Point(15, 15);
            text.Size = new Size(350, 20);
            Controls.Add(text);

            _box.Location = new Point(15, 40);
            _box.Size = new Size(350, 25);
            _box.Text = defaultValue;
            _box.UseSystemPasswordChar = password;
            Controls.Add(_box);

            Button ok = new Button();
            ok.Text = "OK";
            ok.Location = new Point(215, 75);
            ok.Size = new Size(75, 28);
            ok.DialogResult = DialogResult.OK;
            Controls.Add(ok);

            Button cancel = new Button();
            cancel.Text = "Abbrechen";
            cancel.Location = new Point(300, 75);
            cancel.Size = new Size(65, 28);
            cancel.DialogResult = DialogResult.Cancel;
            Controls.Add(cancel);

            AcceptButton = ok;
            CancelButton = cancel;
        }
    }

    internal sealed class BackupForm : Form
    {
        public BackupForm(WalletKey key)
        {
            Text = "Wallet-Backup – geheim halten!";
            FormBorderStyle = FormBorderStyle.FixedDialog;
            StartPosition = FormStartPosition.CenterParent;
            MaximizeBox = false;
            ClientSize = new Size(620, 260);

            Label warning = new Label();
            warning.Text = "Der Seed ist der-private Schlüssel. Wer ihn hat, kontrolliert die Adresse.";
            warning.Location = new Point(20, 15);
            warning.Size = new Size(580, 25);
            warning.ForeColor = Color.DarkRed;
            Controls.Add(warning);

            TextBox box = new TextBox();
            box.Location = new Point(20, 50);
            box.Size = new Size(580, 150);
            box.Multiline = true;
            box.ReadOnly = true;
            box.ScrollBars = ScrollBars.Vertical;
            box.Font = new Font("Consolas", 9F);
            box.Text = "Wallet    : " + key.Name + Environment.NewLine +
                       "Adresse   : " + key.Address + Environment.NewLine +
                       "Seed      : " + Crypto.ToHex(key.Seed) + Environment.NewLine +
                       "MerkleRoot: " + Crypto.ToHex(key.Root) + Environment.NewLine +
                       "Signatur-Index (nächster): " + key.Index + " von " + Engine.LeavesFor(key.Height);
            Controls.Add(box);

            Button copy = new Button();
            copy.Text = "In Zwischenablage";
            copy.Location = new Point(20, 215);
            copy.Size = new Size(150, 30);
            copy.Click += delegate { Clipboard.SetText(box.Text); };
            Controls.Add(copy);

            Button close = new Button();
            close.Text = "Schließen";
            close.Location = new Point(450, 215);
            close.Size = new Size(150, 30);
            close.DialogResult = DialogResult.OK;
            Controls.Add(close);
        }
    }

    internal sealed class WalletForm : Form
    {
        private WalletConfig _config;
        private WalletKey _key;
        private TransactionDraft _draft;
        private readonly BackgroundWorker _syncWorker = new BackgroundWorker();
        private readonly BackgroundWorker _broadcastWorker = new BackgroundWorker();
        private readonly BackgroundWorker _claimWorker = new BackgroundWorker();
        private readonly BackgroundWorker _miningWorker = new BackgroundWorker();
        private readonly System.Windows.Forms.Timer _nodeTimer = new System.Windows.Forms.Timer();
        private SaveCoins.Network.Node _node;
        private long _miningHashes;
        private int _miningBest;

        private ComboBox _walletCombo;
        private TextBox _addressBox;
        private Label _balanceLabel;
        private Label _utxoLabel;
        private ProgressBar _signatureBar;
        private Label _signatureLabel;
        private Label _nodeLabel;
        private TextBox _logBox;

        private Label _fromLabel;
        private ComboBox _contactCombo;
        private TextBox _toBox;
        private NumericUpDown _amount;
        private NumericUpDown _feeRateBox;
        private Label _feeLabel;
        private TextBox _previewBox;
        private Label _broadcastLabel;
        private Button _broadcastButton;

        private TextBox _receiveBox;
        private Label _claimLabel;

        private DataGridView _historyGrid;
        private DataGridView _contactsGrid;
        private TextBox _newContactName;
        private TextBox _newContactAddress;

        private TextBox _messageBox;
        private TextBox _signaturePathBox;
        private TextBox _verifyPathBox;
        private Label _verifyLabel;

        private TextBox _nodeBox;
        private TextBox _torBox;
        private CheckBox _useTor;

        private TextBox _localPortBox;
        private TextBox _localRpcBox;
        private TextBox _localSeedsBox;
        private TextBox _localTorBox;
        private TextBox _localAdvertiseBox;
        private Button _nodeStartButton;
        private Button _nodeStopButton;
        private Label _nodeInfoLabel;
        private TextBox _nodeLogBox;
        private NumericUpDown _mineDifficulty;
        private CheckBox _useNodeDifficulty;
        private NumericUpDown _mineThreads;
        private Label _mineAddressLabel;
        private Label _mineProgressLabel;
        private Label _mineResultLabel;
        private CheckBox _autoClaimCheck;
        private CheckBox _autoMineCheck;
        private CheckBox _autoStartNodeCheck;
        private int _syncTicks;
        private Button _mineStartButton;
        private Button _mineStopButton;
        private readonly Action<string> _nodeLogHandler;

        private sealed class MiningParams
        {
            public BlockHeader Template;
            public int Difficulty;
            public int Threads;
            public string Address;
        }

        private ToolStripStatusLabel _statusNode;
        private ToolStripStatusLabel _statusTor;
        private ToolStripStatusLabel _statusTime;

        public WalletForm()
        {
            Text = "SaveCoins Wallet (SVC) – Post-Quantum";
            StartPosition = FormStartPosition.CenterScreen;
            ClientSize = new Size(900, 600);
            FormBorderStyle = FormBorderStyle.Sizable;
            MinimumSize = new Size(900, 600);

            Engine.EnsureDirectories();
            _config = Engine.LoadConfig();
            _nodeLogHandler = AppendNodeLog;

            BuildTopBar();
            BuildTabs();
            BuildStatusStrip();
            WireWorkers();
            RefreshFeeLabel();

            Load += delegate
            {
                LoadWallets();
                RefreshAll();
                if (_config.AutoStartNode)
                {
                    AppendNodeLog("[" + DateTime.Now.ToString("HH:mm:ss") +
                                  "] Auto-Start des lokalen Nodes ...");
                    StartNode(true);
                }
            };
        }

        protected override void OnFormClosing(FormClosingEventArgs e)
        {
            if (_miningWorker.IsBusy) _miningWorker.CancelAsync();
            StopNode();
            try { PersistNodeSettings(); } catch { }
            base.OnFormClosing(e);
        }

        private void BuildTopBar()
        {
            Controls.Add(MakeLabel("Wallet:", 20, 18, 60));

            _walletCombo = new ComboBox();
            _walletCombo.Location = new Point(85, 14);
            _walletCombo.Size = new Size(220, 28);
            _walletCombo.DropDownStyle = ComboBoxStyle.DropDownList;
            _walletCombo.SelectedIndexChanged += delegate
            {
                if (_walletCombo.SelectedItem != null)
                {
                    SelectWallet(_walletCombo.SelectedItem.ToString());
                }
            };
            Controls.Add(_walletCombo);

            AddTopButton("Neu", 320, delegate { CreateWallet(); });
            AddTopButton("Backup", 410, delegate { ShowBackup(); });
            AddTopButton("Aktualisieren", 500, delegate { StartSync(); });
            AddTopButton("Node-Status", 620, delegate { StartSync(); });
        }

        private void AddTopButton(string text, int x, EventHandler handler)
        {
            Button button = new Button();
            button.Text = text;
            button.Location = new Point(x, 12);
            button.Size = new Size(text == "Aktualisieren" || text == "Node-Status" ? 110 : 80, 30);
            button.Click += handler;
            Controls.Add(button);
        }

        private static Label MakeLabel(string text, int x, int y, int width)
        {
            Label label = new Label();
            label.Text = text;
            label.Location = new Point(x, y);
            label.Size = new Size(width, 22);
            return label;
        }

        private static Label MakeLabel(string text, int x, int y, int width, int height)
        {
            Label label = MakeLabel(text, x, y, width);
            label.Size = new Size(width, height);
            return label;
        }

        private void BuildTabs()
        {
            TabControl tabs = new TabControl();
            tabs.Location = new Point(12, 55);
            tabs.Size = new Size(876, 495);
            Controls.Add(tabs);

            tabs.TabPages.Add(BuildOverviewTab());
            tabs.TabPages.Add(BuildSendTab());
            tabs.TabPages.Add(BuildReceiveTab());
            tabs.TabPages.Add(BuildNodeTab());
            tabs.TabPages.Add(BuildHistoryTab());
            tabs.TabPages.Add(BuildContactsTab());
            tabs.TabPages.Add(BuildSignatureTab());
            tabs.TabPages.Add(BuildSettingsTab());
        }

        private TabPage BuildOverviewTab()
        {
            TabPage page = new TabPage("Übersicht");

            page.Controls.Add(MakeLabel("Empfangsadresse:", 20, 20, 160));
            _addressBox = new TextBox();
            _addressBox.Location = new Point(20, 45);
            _addressBox.Size = new Size(700, 28);
            _addressBox.ReadOnly = true;
            _addressBox.Font = new Font("Consolas", 10F);
            page.Controls.Add(_addressBox);

            Button copy = new Button();
            copy.Text = "Kopieren";
            copy.Location = new Point(730, 44);
            copy.Size = new Size(100, 30);
            copy.Click += delegate { CopyAddress(); };
            page.Controls.Add(copy);

            page.Controls.Add(MakeLabel("Guthaben:", 20, 95, 100));
            _balanceLabel = new Label();
            _balanceLabel.Location = new Point(120, 88);
            _balanceLabel.Size = new Size(320, 40);
            _balanceLabel.Font = new Font("Segoe UI", 16F, FontStyle.Bold);
            page.Controls.Add(_balanceLabel);

            _utxoLabel = MakeLabel("UTXOs: -", 470, 98, 350);
            page.Controls.Add(_utxoLabel);

            page.Controls.Add(MakeLabel("PQ-Signaturplätze:", 20, 145, 150));
            _signatureBar = new ProgressBar();
            _signatureBar.Location = new Point(175, 143);
            _signatureBar.Size = new Size(280, 22);
            _signatureBar.Maximum = Engine.LeafCount;
            page.Controls.Add(_signatureBar);
            _signatureLabel = MakeLabel("-", 470, 145, 350);
            page.Controls.Add(_signatureLabel);

            page.Controls.Add(MakeLabel("Node:", 20, 185, 70));
            _nodeLabel = new Label();
            _nodeLabel.Location = new Point(90, 182);
            _nodeLabel.Size = new Size(740, 60);
            page.Controls.Add(_nodeLabel);

            GroupBox quick = new GroupBox();
            quick.Text = "Schnellaktionen";
            quick.Location = new Point(20, 260);
            quick.Size = new Size(810, 85);
            page.Controls.Add(quick);

            AddGroupButton(quick, "Aktualisieren", 20, delegate { StartSync(); });
            AddGroupButton(quick, "Senden", 160, delegate { SelectTab(page.Parent as TabControl, 1); });
            AddGroupButton(quick, "Empfangen", 300, delegate { SelectTab(page.Parent as TabControl, 2); });
            AddGroupButton(quick, "Verlauf", 440, delegate { SelectTab(page.Parent as TabControl, 3); });
            AddGroupButton(quick, "Kontakte", 580, delegate { SelectTab(page.Parent as TabControl, 4); });

            page.Controls.Add(MakeLabel("Letzte Ereignisse:", 20, 360, 200));
            _logBox = new TextBox();
            _logBox.Location = new Point(20, 385);
            _logBox.Size = new Size(810, 95);
            _logBox.Multiline = true;
            _logBox.ReadOnly = true;
            _logBox.ScrollBars = ScrollBars.Vertical;
            _logBox.Font = new Font("Consolas", 9F);
            page.Controls.Add(_logBox);
            return page;
        }

        private static void AddGroupButton(GroupBox group, string text, int x, EventHandler handler)
        {
            Button button = new Button();
            button.Text = text;
            button.Location = new Point(x, 28);
            button.Size = new Size(125, 32);
            button.Click += handler;
            group.Controls.Add(button);
        }

        private static void SelectTab(TabControl tabs, int index)
        {
            if (tabs != null && index >= 0 && index < tabs.TabPages.Count)
            {
                tabs.SelectedIndex = index;
            }
        }

        private TabPage BuildSendTab()
        {
            TabPage page = new TabPage("Senden");

            page.Controls.Add(MakeLabel("Von:", 20, 20, 60));
            _fromLabel = MakeLabel("-", 90, 20, 700);
            page.Controls.Add(_fromLabel);

            page.Controls.Add(MakeLabel("Empfänger:", 20, 60, 100));
            _contactCombo = new ComboBox();
            _contactCombo.Location = new Point(130, 55);
            _contactCombo.Size = new Size(360, 28);
            _contactCombo.DropDownStyle = ComboBoxStyle.DropDownList;
            page.Controls.Add(_contactCombo);

            Button useContact = new Button();
            useContact.Text = "Kontakt übernehmen";
            useContact.Location = new Point(505, 54);
            useContact.Size = new Size(160, 30);
            useContact.Click += delegate
            {
                if (_contactCombo.SelectedItem != null)
                {
                    string text = _contactCombo.SelectedItem.ToString();
                    int split = text.IndexOf(" - ", StringComparison.Ordinal);
                    _toBox.Text = split > 0 ? text.Substring(split + 3) : text;
                }
            };
            page.Controls.Add(useContact);

            _toBox = new TextBox();
            _toBox.Location = new Point(130, 95);
            _toBox.Size = new Size(690, 28);
            _toBox.Font = new Font("Consolas", 10F);
            page.Controls.Add(_toBox);

            page.Controls.Add(MakeLabel("Betrag (SVC):", 20, 140, 110));
            _amount = new NumericUpDown();
            _amount.Location = new Point(130, 135);
            _amount.Size = new Size(200, 28);
            _amount.Minimum = Crypto.MinFeeAmount;
            _amount.Maximum = 1000000000;
            _amount.ValueChanged += delegate { RefreshFeeLabel(); };
            page.Controls.Add(_amount);
            _feeRateBox = new NumericUpDown();
            _feeRateBox.Location = new Point(350, 135);
            _feeRateBox.Size = new Size(70, 28);
            _feeRateBox.Minimum = 1.0m;
            _feeRateBox.Maximum = 2.0m;
            _feeRateBox.DecimalPlaces = 1;
            _feeRateBox.Increment = 0.1m;
            _feeRateBox.Value = (decimal)(Crypto.ClampFeeRate(_config.FeeRate) * 100.0);
            _feeRateBox.ValueChanged += delegate { RefreshFeeLabel(); };
            page.Controls.Add(_feeRateBox);
            page.Controls.Add(MakeLabel("% Gebühr", 425, 140, 80));
            _feeLabel = MakeLabel("", 510, 140, 310);
            page.Controls.Add(_feeLabel);

            Button create = new Button();
            create.Text = "Transaktion erstellen & signieren";
            create.Location = new Point(20, 180);
            create.Size = new Size(320, 36);
            create.Click += CreateTransaction;
            page.Controls.Add(create);

            Label warning = MakeLabel("Hinweis: Jede Transaktion verbraucht einen der 16 PQ-Einmal-Signaturen.", 360, 186, 480);
            warning.ForeColor = Color.DarkRed;
            page.Controls.Add(warning);

            page.Controls.Add(MakeLabel("Vorschau / signierte Transaktion:", 20, 230, 300));
            _previewBox = new TextBox();
            _previewBox.Location = new Point(20, 255);
            _previewBox.Size = new Size(810, 145);
            _previewBox.Multiline = true;
            _previewBox.ReadOnly = true;
            _previewBox.ScrollBars = ScrollBars.Vertical;
            _previewBox.Font = new Font("Consolas", 9F);
            page.Controls.Add(_previewBox);

            _broadcastButton = new Button();
            _broadcastButton.Text = "An Node senden (Tor)";
            _broadcastButton.Location = new Point(20, 415);
            _broadcastButton.Size = new Size(200, 36);
            _broadcastButton.Enabled = false;
            _broadcastButton.Click += BroadcastTransaction;
            page.Controls.Add(_broadcastButton);

            _broadcastLabel = MakeLabel("-", 240, 422, 590);
            page.Controls.Add(_broadcastLabel);
            return page;
        }

        private TabPage BuildReceiveTab()
        {
            TabPage page = new TabPage("Empfangen");

            _receiveBox = new TextBox();
            _receiveBox.Location = new Point(20, 30);
            _receiveBox.Size = new Size(810, 55);
            _receiveBox.ReadOnly = true;
            _receiveBox.Font = new Font("Consolas", 14F);
            page.Controls.Add(_receiveBox);

            Button copy = new Button();
            copy.Text = "Adresse kopieren";
            copy.Location = new Point(20, 100);
            copy.Size = new Size(180, 36);
            copy.Click += delegate { CopyAddress(); };
            page.Controls.Add(copy);

            page.Controls.Add(MakeLabel("Teile diese Adresse, um SVC zu empfangen. Prüfe vor dem Senden immer die vollständige Adresse.", 220, 108, 610));

            GroupBox demo = new GroupBox();
            demo.Text = "Keine lokale Geld-Simulation";
            demo.Location = new Point(20, 170);
            demo.Size = new Size(760, 130);
            page.Controls.Add(demo);

            Label demoInfo = MakeLabel(
                "Lokale Gutschriften wurden entfernt. Guthaben entsteht nur noch über " +
                "verifizierte Coinbase-Rewards aus Blöcken oder signierte Überweisungen.",
                20, 35, 720, 70);
            demoInfo.ForeColor = Color.DarkRed;
            demo.Controls.Add(demoInfo);

            Button claim = new Button();
            claim.Text = "Rewards vom Testnetz holen";
            claim.Location = new Point(20, 330);
            claim.Size = new Size(240, 36);
            claim.Click += delegate { StartClaim(); };
            page.Controls.Add(claim);

            _claimLabel = MakeLabel("Coinbase-Blöcke des Nodes einlösen.", 280, 338, 550);
            page.Controls.Add(_claimLabel);
            return page;
        }

        private TabPage BuildNodeTab()
        {
            TabPage page = new TabPage("Node & Mining");

            GroupBox nodeGroup = new GroupBox();
            nodeGroup.Text = "Lokaler P2P-Node (läuft im Wallet-Prozess)";
            nodeGroup.Location = new Point(15, 15);
            nodeGroup.Size = new Size(840, 155);
            page.Controls.Add(nodeGroup);

            nodeGroup.Controls.Add(MakeLabel("P2P-Port:", 15, 27, 75));
            _localPortBox = new TextBox();
            _localPortBox.Location = new Point(95, 20);
            _localPortBox.Size = new Size(70, 25);
            _localPortBox.Text = _config.LocalPort.ToString(CultureInfo.InvariantCulture);
            nodeGroup.Controls.Add(_localPortBox);

            nodeGroup.Controls.Add(MakeLabel("RPC-Port:", 175, 27, 75));
            _localRpcBox = new TextBox();
            _localRpcBox.Location = new Point(255, 20);
            _localRpcBox.Size = new Size(70, 25);
            _localRpcBox.Text = _config.LocalRpcPort.ToString(CultureInfo.InvariantCulture);
            nodeGroup.Controls.Add(_localRpcBox);

            nodeGroup.Controls.Add(MakeLabel("Tor-SOCKS:", 335, 27, 85));
            _localTorBox = new TextBox();
            _localTorBox.Location = new Point(425, 20);
            _localTorBox.Size = new Size(130, 25);
            _localTorBox.Text = _config.UseTor ? _config.TorProxy : "";
            nodeGroup.Controls.Add(_localTorBox);

            nodeGroup.Controls.Add(MakeLabel("Advertise:", 565, 27, 75));
            _localAdvertiseBox = new TextBox();
            _localAdvertiseBox.Location = new Point(645, 20);
            _localAdvertiseBox.Size = new Size(180, 25);
            _localAdvertiseBox.Text = _config.Advertise;
            nodeGroup.Controls.Add(_localAdvertiseBox);

            nodeGroup.Controls.Add(MakeLabel("Seeds:", 15, 72, 60));
            _localSeedsBox = new TextBox();
            _localSeedsBox.Location = new Point(95, 60);
            _localSeedsBox.Size = new Size(730, 25);
            _localSeedsBox.Text = _config.LocalSeeds;
            nodeGroup.Controls.Add(_localSeedsBox);

            _nodeStartButton = new Button();
            _nodeStartButton.Text = "Node starten";
            _nodeStartButton.Location = new Point(15, 95);
            _nodeStartButton.Size = new Size(140, 34);
            _nodeStartButton.Click += delegate { StartNode(); };
            nodeGroup.Controls.Add(_nodeStartButton);

            _nodeStopButton = new Button();
            _nodeStopButton.Text = "Node stoppen";
            _nodeStopButton.Location = new Point(165, 95);
            _nodeStopButton.Size = new Size(120, 34);
            _nodeStopButton.Enabled = false;
            _nodeStopButton.Click += delegate { StopNode(); };
            nodeGroup.Controls.Add(_nodeStopButton);

            _autoStartNodeCheck = new CheckBox();
            _autoStartNodeCheck.Text = "Node beim Wallet-Start automatisch starten (Tor aus Einstellungen)";
            _autoStartNodeCheck.Location = new Point(15, 128);
            _autoStartNodeCheck.Size = new Size(270, 22);
            _autoStartNodeCheck.Checked = _config.AutoStartNode;
            nodeGroup.Controls.Add(_autoStartNodeCheck);

            _nodeInfoLabel = MakeLabel("Node nicht gestartet.", 300, 88, 525, 62);
            nodeGroup.Controls.Add(_nodeInfoLabel);

            GroupBox mineGroup = new GroupBox();
            mineGroup.Text = "Mining (Reward geht an dieses Wallet)";
            mineGroup.Location = new Point(15, 180);
            mineGroup.Size = new Size(420, 215);
            page.Controls.Add(mineGroup);

            mineGroup.Controls.Add(MakeLabel("Difficulty:", 15, 27, 80));
            _mineDifficulty = new NumericUpDown();
            _mineDifficulty.Location = new Point(100, 20);
            _mineDifficulty.Size = new Size(70, 25);
            _mineDifficulty.Minimum = 1;
            _mineDifficulty.Maximum = 32;
            _mineDifficulty.Value = Crypto.InitialDifficulty;
            mineGroup.Controls.Add(_mineDifficulty);

            _useNodeDifficulty = new CheckBox();
            _useNodeDifficulty.Text = "Difficulty vom Node übernehmen (auto)";
            _useNodeDifficulty.Location = new Point(15, 48);
            _useNodeDifficulty.Size = new Size(190, 20);
            _useNodeDifficulty.Checked = true;
            _useNodeDifficulty.CheckedChanged += delegate
            {
                _mineDifficulty.Enabled = !_useNodeDifficulty.Checked;
            };
            _mineDifficulty.Enabled = false;
            mineGroup.Controls.Add(_useNodeDifficulty);

            mineGroup.Controls.Add(MakeLabel("Threads:", 185, 27, 60));
            _mineThreads = new NumericUpDown();
            _mineThreads.Location = new Point(250, 20);
            _mineThreads.Size = new Size(70, 25);
            _mineThreads.Minimum = 1;
            _mineThreads.Maximum = 32;
            _mineThreads.Value = 4;
            mineGroup.Controls.Add(_mineThreads);

            _mineAddressLabel = MakeLabel("Adresse: -", 15, 72, 390, 22);
            mineGroup.Controls.Add(_mineAddressLabel);

            _mineStartButton = new Button();
            _mineStartButton.Text = "Mining starten";
            _mineStartButton.Location = new Point(15, 95);
            _mineStartButton.Size = new Size(150, 34);
            _mineStartButton.Click += delegate { StartMining(); };
            mineGroup.Controls.Add(_mineStartButton);

            _mineStopButton = new Button();
            _mineStopButton.Text = "Stopp";
            _mineStopButton.Location = new Point(175, 95);
            _mineStopButton.Size = new Size(120, 34);
            _mineStopButton.Enabled = false;
            _mineStopButton.Click += delegate { StopMining(); };
            mineGroup.Controls.Add(_mineStopButton);

            _autoClaimCheck = new CheckBox();
            _autoClaimCheck.Text = "Reward auto-claimen";
            _autoClaimCheck.Location = new Point(305, 100);
            _autoClaimCheck.Size = new Size(110, 30);
            _autoClaimCheck.Checked = true;
            mineGroup.Controls.Add(_autoClaimCheck);

            _autoMineCheck = new CheckBox();
            _autoMineCheck.Text = "Auto-Mining";
            _autoMineCheck.Location = new Point(305, 132);
            _autoMineCheck.Size = new Size(110, 30);
            _autoMineCheck.Checked = _config.AutoMine;
            mineGroup.Controls.Add(_autoMineCheck);

            _mineProgressLabel = MakeLabel("Bereit.", 15, 140, 390, 22);
            mineGroup.Controls.Add(_mineProgressLabel);

            _mineResultLabel = MakeLabel("-", 15, 165, 390, 40);
            mineGroup.Controls.Add(_mineResultLabel);

            GroupBox logGroup = new GroupBox();
            logGroup.Text = "Node-Log";
            logGroup.Location = new Point(450, 180);
            logGroup.Size = new Size(405, 215);
            page.Controls.Add(logGroup);

            _nodeLogBox = new TextBox();
            _nodeLogBox.Location = new Point(10, 22);
            _nodeLogBox.Size = new Size(385, 180);
            _nodeLogBox.Multiline = true;
            _nodeLogBox.ReadOnly = true;
            _nodeLogBox.ScrollBars = ScrollBars.Vertical;
            _nodeLogBox.Font = new Font("Consolas", 8F);
            logGroup.Controls.Add(_nodeLogBox);

            Label info = MakeLabel(
                "GUI, CLI-Miner und Standalone-Node arbeiten auf derselben chain.dat. " +
                "Gefundene Blöcke werden direkt an die lokale Kette übergeben und gossipt. " +
                "Die Reward-Adresse ist im MerkleRoot gebunden.",
                15, 405, 840, 75);
            info.ForeColor = Color.DimGray;
            page.Controls.Add(info);

            _nodeTimer.Interval = 1000;
            _nodeTimer.Tick += delegate { RefreshNodeStatus(); };
            return page;
        }

        private TabPage BuildHistoryTab()
        {
            TabPage page = new TabPage("Verlauf");

            _historyGrid = MakeGrid();
            _historyGrid.Location = new Point(20, 20);
            _historyGrid.Size = new Size(810, 400);
            _historyGrid.Columns.Add("Time", "Zeit");
            _historyGrid.Columns.Add("Type", "Typ");
            _historyGrid.Columns.Add("Text", "Ereignis");
            page.Controls.Add(_historyGrid);

            Button refresh = new Button();
            refresh.Text = "Aktualisieren";
            refresh.Location = new Point(20, 435);
            refresh.Size = new Size(150, 32);
            refresh.Click += delegate { RefreshHistory(); };
            page.Controls.Add(refresh);
            return page;
        }

        private TabPage BuildContactsTab()
        {
            TabPage page = new TabPage("Kontakte");

            _contactsGrid = MakeGrid();
            _contactsGrid.Location = new Point(20, 20);
            _contactsGrid.Size = new Size(500, 400);
            _contactsGrid.Columns.Add("Name", "Name");
            _contactsGrid.Columns.Add("Address", "Adresse");
            _contactsGrid.CellDoubleClick += delegate
            {
                if (_contactsGrid.CurrentRow != null && _contactsGrid.CurrentRow.Cells.Count >= 2)
                {
                    _toBox.Text = _contactsGrid.CurrentRow.Cells[1].Value as string ?? "";
                }
            };
            page.Controls.Add(_contactsGrid);

            page.Controls.Add(MakeLabel("Name:", 545, 25, 70));
            _newContactName = new TextBox();
            _newContactName.Location = new Point(620, 20);
            _newContactName.Size = new Size(210, 28);
            page.Controls.Add(_newContactName);

            page.Controls.Add(MakeLabel("Adresse:", 545, 70, 70));
            _newContactAddress = new TextBox();
            _newContactAddress.Location = new Point(620, 65);
            _newContactAddress.Size = new Size(210, 28);
            page.Controls.Add(_newContactAddress);

            Button add = new Button();
            add.Text = "Hinzufügen";
            add.Location = new Point(545, 115);
            add.Size = new Size(140, 32);
            add.Click += delegate
            {
                try
                {
                    Engine.AddContact(_newContactName.Text, _newContactAddress.Text);
                    _newContactName.Clear();
                    _newContactAddress.Clear();
                    RefreshContacts();
                }
                catch (Exception ex)
                {
                    MessageBox.Show(this, ex.Message, "Fehler", MessageBoxButtons.OK, MessageBoxIcon.Error);
                }
            };
            page.Controls.Add(add);

            Button remove = new Button();
            remove.Text = "Entfernen";
            remove.Location = new Point(695, 115);
            remove.Size = new Size(135, 32);
            remove.Click += delegate
            {
                if (_contactsGrid.CurrentRow != null && _contactsGrid.CurrentRow.Cells.Count > 0)
                {
                    string name = _contactsGrid.CurrentRow.Cells[0].Value as string;
                    if (!string.IsNullOrEmpty(name))
                    {
                        Engine.RemoveContact(name);
                        RefreshContacts();
                    }
                }
            };
            page.Controls.Add(remove);
            return page;
        }

        private TabPage BuildSignatureTab()
        {
            TabPage page = new TabPage("Signatur");

            page.Controls.Add(MakeLabel("Nachricht / Daten:", 20, 20, 180));
            _messageBox = new TextBox();
            _messageBox.Location = new Point(20, 45);
            _messageBox.Size = new Size(810, 80);
            _messageBox.Multiline = true;
            page.Controls.Add(_messageBox);

            Button sign = new Button();
            sign.Text = "Signieren (PQ)";
            sign.Location = new Point(20, 140);
            sign.Size = new Size(180, 36);
            sign.Click += delegate
            {
                try
                {
                    if (_key == null) return;
                    if (_key.Index >= Engine.LeavesFor(_key.Height))
                    {
                        MessageBox.Show(this, "Keine Signaturplätze mehr. Neuen Wallet anlegen.", "SaveCoins", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                        return;
                    }
                    string path = Engine.SignMessage(_key, _messageBox.Text);
                    _signaturePathBox.Text = path;
                    RefreshOverview();
                }
                catch (Exception ex)
                {
                    MessageBox.Show(this, ex.Message, "Fehler", MessageBoxButtons.OK, MessageBoxIcon.Error);
                }
            };
            page.Controls.Add(sign);

            _signaturePathBox = new TextBox();
            _signaturePathBox.Location = new Point(215, 145);
            _signaturePathBox.Size = new Size(615, 28);
            _signaturePathBox.ReadOnly = true;
            page.Controls.Add(_signaturePathBox);

            Button verify = new Button();
            verify.Text = "Verifizieren";
            verify.Location = new Point(20, 190);
            verify.Size = new Size(180, 36);
            verify.Click += delegate
            {
                try
                {
                    bool valid = Engine.VerifySignature(_verifyPathBox.Text, _messageBox.Text);
                    _verifyLabel.Text = valid ? "Signatur gültig" : "Signatur ungültig";
                    _verifyLabel.ForeColor = valid ? Color.DarkGreen : Color.DarkRed;
                }
                catch (Exception ex)
                {
                    _verifyLabel.Text = ex.Message;
                    _verifyLabel.ForeColor = Color.DarkRed;
                }
            };
            page.Controls.Add(verify);

            _verifyPathBox = new TextBox();
            _verifyPathBox.Location = new Point(215, 195);
            _verifyPathBox.Size = new Size(615, 28);
            page.Controls.Add(_verifyPathBox);

            _verifyLabel = MakeLabel("-", 20, 245, 800);
            page.Controls.Add(_verifyLabel);
            return page;
        }

        private TabPage BuildSettingsTab()
        {
            TabPage page = new TabPage("Einstellungen");

            page.Controls.Add(MakeLabel("Node (RPC):", 20, 25, 110));
            _nodeBox = new TextBox();
            _nodeBox.Location = new Point(140, 20);
            _nodeBox.Size = new Size(690, 28);
            _nodeBox.Text = _config.Node;
            page.Controls.Add(_nodeBox);

            page.Controls.Add(MakeLabel("Tor SOCKS5:", 20, 70, 110));
            _torBox = new TextBox();
            _torBox.Location = new Point(140, 65);
            _torBox.Size = new Size(690, 28);
            _torBox.Text = _config.TorProxy;
            page.Controls.Add(_torBox);

            _useTor = new CheckBox();
            _useTor.Text = "Alle Node-Verbindungen über Tor leiten";
            _useTor.Location = new Point(140, 110);
            _useTor.Size = new Size(400, 28);
            _useTor.Checked = _config.UseTor;
            page.Controls.Add(_useTor);

            Button save = new Button();
            save.Text = "Speichern";
            save.Location = new Point(20, 160);
            save.Size = new Size(160, 36);
            save.Click += delegate
            {
                _config.Node = _nodeBox.Text.Trim();
                _config.TorProxy = _torBox.Text.Trim();
                _config.UseTor = _useTor.Checked;
                Engine.SaveConfig(_config);
                RefreshStatusLabels();
                MessageBox.Show(this, "Einstellungen gespeichert.", "SaveCoins", MessageBoxButtons.OK, MessageBoxIcon.Information);
            };
            page.Controls.Add(save);

            Button test = new Button();
            test.Text = "Verbindung testen";
            test.Location = new Point(200, 160);
            test.Size = new Size(180, 36);
            test.Click += delegate { StartSync(); };
            page.Controls.Add(test);

            Button encrypt = new Button();
            encrypt.Text = "Wallet verschlüsseln";
            encrypt.Location = new Point(20, 205);
            encrypt.Size = new Size(190, 34);
            encrypt.Click += delegate { ChangeWalletEncryption(true); };
            page.Controls.Add(encrypt);

            Button decrypt = new Button();
            decrypt.Text = "Wallet entschlüsseln";
            decrypt.Location = new Point(225, 205);
            decrypt.Size = new Size(190, 34);
            decrypt.Click += delegate { ChangeWalletEncryption(false); };
            page.Controls.Add(decrypt);

            Label info = new Label();
            info.Text = "Für .onion-Nodes wird unabhängig von der Checkbox immer Tor verwendet.\n" +
                        "Der RPC-Port des Nodes sollte als authentifizierter Hidden Service betrieben werden.\n" +
                        "Tor verbirgt die IP-Adresse, aber nicht Beträge oder Zeitstempel.";
            info.Location = new Point(20, 255);
            info.Size = new Size(810, 90);
            info.ForeColor = Color.DimGray;
            page.Controls.Add(info);
            return page;
        }

        private static DataGridView MakeGrid()
        {
            DataGridView grid = new DataGridView();
            grid.ReadOnly = true;
            grid.AllowUserToAddRows = false;
            grid.AllowUserToDeleteRows = false;
            grid.SelectionMode = DataGridViewSelectionMode.FullRowSelect;
            grid.AutoSizeColumnsMode = DataGridViewAutoSizeColumnsMode.Fill;
            grid.BackgroundColor = SystemColors.Window;
            return grid;
        }

        private void BuildStatusStrip()
        {
            StatusStrip strip = new StatusStrip();
            _statusNode = new ToolStripStatusLabel("Node: -");
            _statusTor = new ToolStripStatusLabel("Tor: -");
            _statusTime = new ToolStripStatusLabel("Sync: -");
            strip.Items.Add(_statusNode);
            strip.Items.Add(new ToolStripSeparator());
            strip.Items.Add(_statusTor);
            strip.Items.Add(new ToolStripSeparator());
            strip.Items.Add(_statusTime);
            Controls.Add(strip);
        }

        private void WireWorkers()
        {
            _syncWorker.WorkerReportsProgress = false;
            _syncWorker.DoWork += delegate(object sender, DoWorkEventArgs e)
            {
                e.Result = Engine.QueryNode(EffectiveConfig());
            };
            _syncWorker.RunWorkerCompleted += delegate(object sender, RunWorkerCompletedEventArgs e)
            {
                if (e.Error == null)
                {
                    NodeStatus status = e.Result as NodeStatus;
                    if (status != null)
                    {
                        _nodeLabel.Text = "Höhe: " + status.Height + "   Tip: " + status.Tip +
                                          "   Peers: " + status.Peers + "   Mempool: " + status.Mempool;
                        _statusNode.Text = "Node: Höhe " + status.Height + ", " + status.Peers + " Peers";
                    }
                    _statusTime.Text = "Sync: " + DateTime.Now.ToString("HH:mm:ss");
                }
                else
                {
                    _nodeLabel.Text = "Fehler: " + e.Error.Message;
                    _statusNode.Text = "Node: nicht erreichbar";
                }
            };

            _broadcastWorker.WorkerReportsProgress = false;
            _broadcastWorker.DoWork += delegate(object sender, DoWorkEventArgs e)
            {
                e.Result = Engine.Broadcast(_draft.FilePath, EffectiveConfig());
            };
            _broadcastWorker.RunWorkerCompleted += delegate(object sender, RunWorkerCompletedEventArgs e)
            {
                _broadcastButton.Enabled = true;
                if (e.Error != null)
                {
                    _broadcastLabel.Text = "Fehler: " + e.Error.Message;
                    _broadcastLabel.ForeColor = Color.DarkRed;
                }
                else
                {
                    string answer = e.Result as string;
                    bool ok = answer != null && answer.StartsWith("OK|", StringComparison.Ordinal);
                    _broadcastLabel.Text = answer;
                    _broadcastLabel.ForeColor = ok ? Color.DarkGreen : Color.DarkRed;
                    if (ok)
                    {
                        try { Engine.ApplyTransaction(_draft.FilePath, EffectiveConfig()); }
                        catch (Exception ex)
                        {
                            _broadcastLabel.Text += " | Ledger: " + ex.Message;
                            _broadcastLabel.ForeColor = Color.DarkRed;
                        }
                        RefreshOverview();
                        RefreshHistory();
                    }
                }
            };

            _claimWorker.DoWork += delegate(object sender, DoWorkEventArgs e)
            {
                long total;
                int rejected;
                int claimed = Engine.ClaimRewards(EffectiveConfig(), _key.Address,
                    out total, out rejected);
                e.Result = claimed + "|" + total + "|" + rejected;
            };
            _claimWorker.RunWorkerCompleted += delegate(object sender, RunWorkerCompletedEventArgs e)
            {
                if (e.Error != null)
                {
                    _claimLabel.Text = "Fehler: " + e.Error.Message;
                    _claimLabel.ForeColor = Color.DarkRed;
                    return;
                }
                string[] parts = (e.Result as string ?? "0|0|0").Split('|');
                int claimed;
                int total;
                int rejected;
                int.TryParse(parts[0], out claimed);
                int.TryParse(parts[1], out total);
                int.TryParse(parts[2], out rejected);
                _claimLabel.Text = "Eingeloest: " + claimed + " Bloecke (" + total +
                                   " SVC), abgelehnt: " + rejected;
                _claimLabel.ForeColor = claimed > 0 ? Color.DarkGreen : SystemColors.ControlText;
                RefreshOverview();
                RefreshHistory();
            };

            _miningWorker.WorkerSupportsCancellation = true;
            _miningWorker.DoWork += delegate(object sender, DoWorkEventArgs e)
            {
                BackgroundWorker self = (BackgroundWorker)sender;
                MiningParams p = (MiningParams)e.Argument;
                object sync = new object();
                MineResult found = null;
                long[] perThread = new long[p.Threads];
                Thread[] workers = new Thread[p.Threads];

                for (int t = 0; t < p.Threads; t++)
                {
                    int index = t;
                    workers[t] = new Thread(delegate()
                    {
                        MineResult result = Miner.Mine(p.Template, p.Difficulty,
                            delegate { return self.CancellationPending; },
                            delegate(MineProgress progress)
                            {
                                perThread[index] = progress.Hashes;
                                long sum = 0;
                                for (int k = 0; k < perThread.Length; k++) sum += perThread[k];
                                Interlocked.Exchange(ref _miningHashes, sum);
                                if (progress.Best > _miningBest)
                                {
                                    Interlocked.Exchange(ref _miningBest, progress.Best);
                                }
                            },
                            (ulong)index, (ulong)p.Threads);
                        if (result != null)
                        {
                            lock (sync)
                            {
                                if (found == null)
                                {
                                    found = result;
                                    self.CancelAsync();
                                }
                            }
                        }
                    });
                    workers[t].IsBackground = true;
                    workers[t].Start();
                }
                foreach (Thread thread in workers) thread.Join();

                if (found == null)
                {
                    e.Result = "ABORT";
                    return;
                }

                string headerHex = Crypto.ToHex(found.HeaderBytes);
                string hashHex = Crypto.ToHex(found.Hash);
                string submit;
                if (_node != null && _node.IsRunning)
                {
                    submit = _node.SubmitBlock(headerHex, hashHex, p.Address)
                        ? "OK|lokaler Node" : "ERR|Block abgelehnt";
                }
                else
                {
                    try
                    {
                        submit = Engine.SubmitBlock(EffectiveConfig(), headerHex, hashHex, p.Address);
                    }
                    catch (Exception ex)
                    {
                        submit = "ERR|" + ex.Message;
                    }
                }
                e.Result = "FOUND|" + found.Nonce + "|" + hashHex + "|" +
                           found.LeadingZeros + "|" + found.Hashes + "|" +
                           found.ElapsedMs.ToString("N0") + "|" + submit;
            };
            _miningWorker.RunWorkerCompleted += delegate(object sender, RunWorkerCompletedEventArgs e)
            {
                _mineStartButton.Enabled = true;
                _mineStopButton.Enabled = false;
                if (_node == null || !_node.IsRunning) _nodeTimer.Stop();
                if (e.Error != null)
                {
                    _mineResultLabel.Text = "Fehler: " + e.Error.Message;
                    _mineResultLabel.ForeColor = Color.DarkRed;
                    return;
                }
                string answer = e.Result as string ?? "ABORT";
                if (answer == "ABORT")
                {
                    _mineProgressLabel.Text = "Mining abgebrochen.";
                    _mineResultLabel.Text = "-";
                    return;
                }
                // Nur die ersten sechs Trennzeichen aufteilen: die Submit-Antwort
                // selbst enthaelt ein "|" (OK|... bzw. ERR|...).
                string[] parts = answer.Split(new char[] { '|' }, 7);
                bool ok = parts.Length >= 7 && parts[6].StartsWith("OK|", StringComparison.Ordinal);
                _mineResultLabel.Text = "Nonce " + parts[1] + ", " + parts[3] + " Nullbits, " +
                                        parts[5] + " ms | " + parts[6];
                _mineResultLabel.ForeColor = ok ? Color.DarkGreen : Color.DarkRed;
                _mineProgressLabel.Text = ok ? "Block akzeptiert." : "Block nicht akzeptiert.";
                RefreshNodeStatus();
                RefreshOverview();
                RefreshHistory();
                if (ok && _autoClaimCheck.Checked && !_claimWorker.IsBusy)
                {
                    StartClaim();
                }
                if (ok && _autoMineCheck.Checked)
                {
                    // Neue Spitze vom Node holen und die Kette automatisch weiterbauen.
                    StartMining();
                }
            };
        }

        private void StartClaim()
        {
            if (_key == null)
            {
                MessageBox.Show(this, "Bitte zuerst ein Wallet auswählen.", "SaveCoins",
                    MessageBoxButtons.OK, MessageBoxIcon.Warning);
                return;
            }
            if (_claimWorker.IsBusy) return;
            _claimLabel.Text = "Frage Kette vom Node ab ...";
            _claimLabel.ForeColor = SystemColors.ControlText;
            _claimWorker.RunWorkerAsync();
        }

        private void PersistNodeSettings()
        {
            int port;
            if (int.TryParse(_localPortBox.Text.Trim(), out port) &&
                port >= 1024 && port <= 65535)
            {
                _config.LocalPort = port;
            }
            int rpc;
            if (int.TryParse(_localRpcBox.Text.Trim(), out rpc) &&
                rpc >= 1 && rpc <= 65535)
            {
                _config.LocalRpcPort = rpc;
            }
            _config.LocalSeeds = _localSeedsBox.Text.Trim();
            _config.Advertise = _localAdvertiseBox.Text.Trim();
            if (_localTorBox.Text.Trim().Length > 0) _config.TorProxy = _localTorBox.Text.Trim();
            if (_autoStartNodeCheck != null) _config.AutoStartNode = _autoStartNodeCheck.Checked;
            if (_autoMineCheck != null) _config.AutoMine = _autoMineCheck.Checked;
            Engine.SaveConfig(_config);
        }

        private WalletConfig EffectiveConfig()
        {
            if (_node == null || !_node.IsRunning || _node.RpcPort <= 0) return _config;

            // Der eingebettete Node RPC lauscht nur auf Loopback und darf nicht
            // über Tor angesprochen werden - auch wenn global Tor aktiv ist.
            WalletConfig cfg = new WalletConfig();
            cfg.Node = "127.0.0.1:" + _node.RpcPort;
            cfg.TorProxy = _config.TorProxy;
            cfg.UseTor = false;
            cfg.LastWallet = _config.LastWallet;
            return cfg;
        }

        private static long UnixSeconds()
        {
            return (long)(DateTime.UtcNow -
                new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalSeconds;
        }

        private void AppendNodeLog(string text)
        {
            if (_nodeLogBox == null) return;
            if (_nodeLogBox.InvokeRequired)
            {
                try { _nodeLogBox.BeginInvoke(new Action<string>(AppendNodeLog), text); }
                catch { }
                return;
            }
            if (_nodeLogBox.TextLength > 16000) _nodeLogBox.Clear();
            _nodeLogBox.AppendText(text + Environment.NewLine);
        }

        private void Warn(string text, bool silent, string title)
        {
            if (silent)
            {
                AppendNodeLog("[" + DateTime.Now.ToString("HH:mm:ss") + "] " + text);
                return;
            }
            MessageBox.Show(this, text, title, MessageBoxButtons.OK, MessageBoxIcon.Warning);
        }

        private void StartNode()
        {
            StartNode(false);
        }

        private void StartNode(bool silent)
        {
            if (_node != null && _node.IsRunning) return;

            int port;
            int rpc;
            if (!int.TryParse(_localPortBox.Text.Trim(), out port) ||
                port < 1024 || port > 65535)
            {
                Warn("P2P-Port muss zwischen 1024 und 65535 liegen.", silent, "SaveCoins");
                return;
            }
            if (!int.TryParse(_localRpcBox.Text.Trim(), out rpc) ||
                rpc < 1 || rpc > 65535)
            {
                Warn("RPC-Port muss zwischen 1 und 65535 liegen.", silent, "SaveCoins");
                return;
            }
            if (port == rpc)
            {
                Warn("P2P- und RPC-Port müssen unterschiedlich sein.", silent, "SaveCoins");
                return;
            }

            List<string> seeds = new List<string>();
            foreach (string raw in _localSeedsBox.Text.Split(
                new char[] { ',', ';', ' ', '\t', '\r', '\n' },
                StringSplitOptions.RemoveEmptyEntries))
            {
                seeds.Add(raw.Trim());
            }

            string tor = _localTorBox.Text.Trim();
            if (tor.Length == 0 && _config.UseTor) tor = _config.TorProxy;
            string advertise = _localAdvertiseBox.Text.Trim();
            PersistNodeSettings();
            _node = new Node(port, seeds, tor, advertise, rpc, "chain.dat");
            Node.LogEvent -= _nodeLogHandler;
            Node.LogEvent += _nodeLogHandler;

            try
            {
                _node.Start();
            }
            catch (Exception ex)
            {
                Node.LogEvent -= _nodeLogHandler;
                _node = null;
                Warn("Node konnte nicht starten: " + ex.Message, silent, "Fehler");
                return;
            }

            _config.Node = "127.0.0.1:" + rpc;
            if (tor.Length > 0) _config.TorProxy = tor;
            Engine.SaveConfig(_config);
            if (_nodeBox != null) _nodeBox.Text = _config.Node;
            if (_torBox != null) _torBox.Text = _config.TorProxy;

            _nodeStartButton.Enabled = false;
            _nodeStopButton.Enabled = true;
            _nodeTimer.Start();
            RefreshNodeStatus();
            StartSync();
        }

        private void StopNode()
        {
            if (_node == null) return;
            Node.LogEvent -= _nodeLogHandler;
            _node.Stop();
            _node = null;
            if (!_miningWorker.IsBusy) _nodeTimer.Stop();
            _nodeStartButton.Enabled = true;
            _nodeStopButton.Enabled = false;
            _nodeInfoLabel.Text = "Node nicht gestartet.";
            AppendNodeLog("[" + DateTime.Now.ToString("HH:mm:ss") + "] Node gestoppt.");
        }

        private void RefreshNodeStatus()
        {
            _syncTicks++;
            if (_syncTicks >= 30)
            {
                _syncTicks = 0;
                if (!_syncWorker.IsBusy) StartSync();
            }

            if (_node == null || !_node.IsRunning)
            {
                _nodeStartButton.Enabled = true;
                _nodeStopButton.Enabled = false;
                return;
            }

            int height;
            string hashHex;
            int difficulty;
            _node.GetTip(out height, out hashHex, out difficulty);
            string shortHash = hashHex != null && hashHex.Length > 16
                ? hashHex.Substring(0, 16) + "..." : (hashHex ?? "-");
            _nodeInfoLabel.Text = "P2P " + _node.Port + " | RPC 127.0.0.1:" + _node.RpcPort +
                                  Environment.NewLine +
                                  "Höhe " + height + ", Tip " + shortHash +
                                  ", Difficulty " + difficulty + Environment.NewLine +
                                  "Chain: " + _node.ChainPath;

            if (_miningWorker.IsBusy)
            {
                _mineProgressLabel.Text =
                    Interlocked.Read(ref _miningHashes).ToString(CultureInfo.InvariantCulture) +
                    " H, best " + _miningBest + " Nullbits";
            }
        }

        private void StartMining()
        {
            if (_key == null)
            {
                MessageBox.Show(this, "Bitte zuerst ein Wallet auswählen.", "SaveCoins",
                    MessageBoxButtons.OK, MessageBoxIcon.Warning);
                return;
            }
            if (_miningWorker.IsBusy) return;

            int difficulty = (int)_mineDifficulty.Value;
            bool useNodeDifficulty = _useNodeDifficulty == null || _useNodeDifficulty.Checked;
            int height;
            string previousHash;
            int tipDifficulty;

            try
            {
                if (_node != null && _node.IsRunning)
                {
                    if (!_node.GetTip(out height, out previousHash, out tipDifficulty) ||
                        string.IsNullOrEmpty(previousHash) || previousHash == "-")
                    {
                        throw new InvalidOperationException("Lokaler Node hat keinen Tip.");
                    }
                }
                else
                {
                    if (!Engine.QueryTip(EffectiveConfig(), out height, out previousHash,
                            out tipDifficulty) ||
                        string.IsNullOrEmpty(previousHash) || previousHash == "-")
                    {
                        throw new InvalidOperationException("Node hat keinen Tip.");
                    }
                }
                Crypto.FromHex(previousHash);
                if (useNodeDifficulty && tipDifficulty > 0)
                {
                    difficulty = tipDifficulty;
                    decimal shown = tipDifficulty;
                    if (shown < _mineDifficulty.Minimum) shown = _mineDifficulty.Minimum;
                    if (shown > _mineDifficulty.Maximum) shown = _mineDifficulty.Maximum;
                    _mineDifficulty.Value = shown;
                }
            }
            catch (Exception ex)
            {
                MessageBox.Show(this, "Node-Tip nicht lesbar: " + ex.Message,
                    "Fehler", MessageBoxButtons.OK, MessageBoxIcon.Error);
                return;
            }

            BlockHeader template = new BlockHeader();
            template.Version = 1;
            template.PreviousHash = Crypto.FromHex(previousHash);
            template.MerkleRoot = Crypto.CoinbaseRoot(_key.Address);
            template.Timestamp = UnixSeconds();
            template.DifficultyBits = difficulty;

            MiningParams p = new MiningParams();
            p.Template = template;
            p.Difficulty = difficulty;
            p.Threads = (int)_mineThreads.Value;
            p.Address = _key.Address;

            _mineAddressLabel.Text = "Adresse: " + _key.Address;
            _mineProgressLabel.Text = "Mining läuft ...";
            _mineResultLabel.Text = "-";
            _mineResultLabel.ForeColor = SystemColors.ControlText;
            Interlocked.Exchange(ref _miningHashes, 0L);
            Interlocked.Exchange(ref _miningBest, 0);
            _mineStartButton.Enabled = false;
            _mineStopButton.Enabled = true;
            _nodeTimer.Start();
            _miningWorker.RunWorkerAsync(p);
        }

        private void StopMining()
        {
            if (_miningWorker.IsBusy) _miningWorker.CancelAsync();
        }

        private string AskWalletPassword(string name)
        {
            PromptForm prompt = new PromptForm("Wallet entschlüsseln",
                "Passwort für " + name + ":", "", true);
            if (prompt.ShowDialog(this) != DialogResult.OK || prompt.Value.Length == 0)
            {
                throw new InvalidOperationException("Passwort wurde nicht eingegeben.");
            }
            return prompt.Value;
        }

        private WalletKey LoadWalletWithPassword(string name)
        {
            for (int attempt = 0; attempt < 3; attempt++)
            {
                try { return Engine.LoadWallet(name); }
                catch (PasswordRequiredException) { }

                try { return Engine.LoadWallet(name, AskWalletPassword(name)); }
                catch (Exception ex)
                {
                    if (attempt == 2)
                    {
                        throw new InvalidDataException(
                            "Passwort falsch oder Wallet beschädigt: " + ex.Message);
                    }
                }
            }
            throw new InvalidOperationException("Wallet konnte nicht geladen werden.");
        }

        private bool SelectWallet(string name)
        {
            try
            {
                _key = LoadWalletWithPassword(name);
                _config.LastWallet = _key.Name;
                Engine.SaveConfig(_config);
                RefreshAll();
                return true;
            }
            catch (Exception ex)
            {
                MessageBox.Show(this, ex.Message, "Wallet", MessageBoxButtons.OK, MessageBoxIcon.Error);
                return false;
            }
        }

        private void LoadWallets()
        {
            _walletCombo.Items.Clear();
            foreach (string name in Engine.ListWallets())
            {
                _walletCombo.Items.Add(name);
            }
            if (_walletCombo.Items.Count > 0)
            {
                string target = _config.LastWallet;
                int index = _walletCombo.Items.IndexOf(target);
                _walletCombo.SelectedIndex = index >= 0 ? index : 0;
            }
        }

        private void ChangeWalletEncryption(bool encrypt)
        {
            if (_key == null)
            {
                MessageBox.Show(this, "Bitte zuerst ein Wallet auswählen.", "SaveCoins",
                    MessageBoxButtons.OK, MessageBoxIcon.Warning);
                return;
            }
            string name = _key.Name;
            try
            {
                if (encrypt)
                {
                    PromptForm prompt = new PromptForm("Wallet verschlüsseln",
                        "Neues Passwort (mindestens 8 Zeichen):", "", true);
                    if (prompt.ShowDialog(this) != DialogResult.OK) return;
                    if (prompt.Value.Length < 8)
                    {
                        throw new ArgumentException("Passwort muss mindestens 8 Zeichen haben.");
                    }
                    Engine.EncryptWallet(name, prompt.Value);
                    _key = Engine.LoadWallet(name, prompt.Value);
                }
                else
                {
                    Engine.DecryptWallet(name, AskWalletPassword(name));
                    _key = Engine.LoadWallet(name);
                }
                RefreshAll();
                MessageBox.Show(this,
                    encrypt ? "Wallet verschlüsselt." : "Wallet entschlüsselt.",
                    "SaveCoins", MessageBoxButtons.OK, MessageBoxIcon.Information);
            }
            catch (Exception ex)
            {
                MessageBox.Show(this, ex.Message, "Fehler", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
        }

        private void CreateWallet()
        {
            PromptForm prompt = new PromptForm("Neues Wallet", "Name des Wallets:", "wallet" + (Engine.ListWallets().Count + 1));
            if (prompt.ShowDialog(this) != DialogResult.OK || prompt.Value.Length == 0)
            {
                return;
            }
            try
            {
                WalletKey key = Engine.CreateWallet(prompt.Value);
                LoadWallets();
                _walletCombo.SelectedItem = key.Name;
                MessageBox.Show(this, "Wallet erstellt:\n" + key.Address, "SaveCoins", MessageBoxButtons.OK, MessageBoxIcon.Information);
            }
            catch (Exception ex)
            {
                MessageBox.Show(this, ex.Message, "Fehler", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
        }

        private void ShowBackup()
        {
            if (_key == null) return;
            BackupForm form = new BackupForm(_key);
            form.ShowDialog(this);
        }

        private void CopyAddress()
        {
            if (_key == null) return;
            Clipboard.SetText(_key.Address);
            MessageBox.Show(this, "Adresse kopiert.", "SaveCoins", MessageBoxButtons.OK, MessageBoxIcon.Information);
        }

        private void StartSync()
        {
            if (!_syncWorker.IsBusy)
            {
                _syncWorker.RunWorkerAsync();
            }
        }

        private void CreateTransaction(object sender, EventArgs e)
        {
            try
            {
                if (_key == null)
                {
                    MessageBox.Show(this, "Bitte zuerst ein Wallet auswählen.", "SaveCoins", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                    return;
                }
                string recipient = _toBox.Text.Trim();
                if (!recipient.StartsWith("S", StringComparison.Ordinal) || recipient.Length < 20)
                {
                    MessageBox.Show(this, "Bitte eine gültige SVC-Adresse eingeben.", "SaveCoins", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                    return;
                }
                if (_key.Index >= Engine.LeavesFor(_key.Height))
                {
                    MessageBox.Show(this, "Keine Signaturplätze mehr. Bitte ein neues Wallet anlegen.", "SaveCoins", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                    return;
                }

                string feeTo = ResolveFeeRecipient();
                _config.FeeRate = FeeRateValue();
                Engine.SaveConfig(_config);
                _draft = Engine.CreateTransaction(_key, recipient, (long)_amount.Value,
                    _config.FeeRate, feeTo);
                _previewBox.Text =
                    "TXID        : " + _draft.TxId + Environment.NewLine +
                    "Von         : " + _draft.From + Environment.NewLine +
                    "An          : " + _draft.To + Environment.NewLine +
                    "Betrag      : " + _draft.Amount + " SVC" + Environment.NewLine +
                    "Gebuehr     : " + _draft.Fee + " SVC (" +
                        (_draft.FeeRate * 100).ToString("0.0", CultureInfo.InvariantCulture) +
                        " %) an " + _draft.FeeTo + Environment.NewLine +
                    "Wechselgeld : " + _draft.Change + " SVC" + Environment.NewLine +
                    "Signatur#   : " + _draft.SignatureIndex + " von " +
                        Engine.LeavesFor(_key.Height) + Environment.NewLine +
                    "Datei       : " + _draft.FilePath + Environment.NewLine +
                    "Signatur ungültig machen, falls Nachricht geändert wird.";
                _broadcastButton.Enabled = true;
                _broadcastLabel.Text = "Bereit zum Senden.";
                _broadcastLabel.ForeColor = Color.DarkGreen;
                RefreshOverview();
                RefreshHistory();
            }
            catch (Exception ex)
            {
                MessageBox.Show(this, ex.Message, "Fehler", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
        }

        private void BroadcastTransaction(object sender, EventArgs e)
        {
            if (_draft == null || _broadcastWorker.IsBusy) return;
            _broadcastButton.Enabled = false;
            _broadcastLabel.Text = "Sende über " + (_config.UseTor ? "Tor ..." : "direkte Verbindung ...");
            _broadcastWorker.RunWorkerAsync();
        }

        private void RefreshAll()
        {
            RefreshOverview();
            RefreshHistory();
            RefreshContacts();
            RefreshStatusLabels();
            if (_key == null) return;
            _fromLabel.Text = _key.Name + "  (" + _key.Address + ")";
            _receiveBox.Text = _key.Address;
            _addressBox.Text = _key.Address;
            _previewBox.Text = "";
            _broadcastButton.Enabled = false;
            _broadcastLabel.Text = "-";
            if (!_syncWorker.IsBusy) StartSync();
        }

        private void RefreshOverview()
        {
            if (_key == null)
            {
                _balanceLabel.Text = "-";
                _utxoLabel.Text = "UTXOs: -";
                _signatureLabel.Text = "-";
                _signatureBar.Value = 0;
                return;
            }
            int count;
            long balance = Engine.Balance(_key.Address, out count);
            _balanceLabel.Text = balance.ToString(CultureInfo.InvariantCulture) + " SVC";
            _utxoLabel.Text = "UTXOs: " + count;
            int leaves = Engine.LeavesFor(_key.Height);
            int remaining = leaves - _key.Index;
            _signatureBar.Maximum = leaves;
            _signatureBar.Value = Math.Min(_key.Index, leaves);
            _signatureLabel.Text = "Verbraucht: " + _key.Index + " / " + leaves +
                                   "  (frei: " + remaining + ")";
            _signatureLabel.ForeColor = remaining <= 2 ? Color.DarkRed : SystemColors.ControlText;
        }

        private void RefreshHistory()
        {
            if (_historyGrid == null) return;
            _historyGrid.Rows.Clear();
            foreach (HistoryEntry entry in Engine.History())
            {
                _historyGrid.Rows.Add(entry.Time, entry.Type, entry.Text);
            }
            if (_logBox != null)
            {
                List<string> lines = new List<string>();
                foreach (HistoryEntry entry in Engine.History())
                {
                    lines.Add(entry.Time + "  " + entry.Type + "  " + entry.Text);
                    if (lines.Count >= 8) break;
                }
                _logBox.Text = string.Join(Environment.NewLine, lines.ToArray());
            }
        }

        private void RefreshContacts()
        {
            if (_contactsGrid == null) return;
            _contactsGrid.Rows.Clear();
            foreach (KeyValuePair<string, string> contact in Engine.Contacts())
            {
                _contactsGrid.Rows.Add(contact.Key, contact.Value);
            }
            if (_contactCombo != null)
            {
                _contactCombo.Items.Clear();
                foreach (KeyValuePair<string, string> contact in Engine.Contacts())
                {
                    _contactCombo.Items.Add(contact.Key + " - " + contact.Value);
                }
            }
        }

        private double FeeRateValue()
        {
            if (_feeRateBox == null) return Crypto.ClampFeeRate(_config.FeeRate);
            return Crypto.ClampFeeRate((double)(_feeRateBox.Value / 100m));
        }

        private void RefreshFeeLabel()
        {
            if (_feeLabel == null) return;
            long amount = _amount == null ? 0 : (long)_amount.Value;
            long fee = Crypto.CalculateFee(amount, FeeRateValue());
            _feeLabel.Text = "Gebühr: " + fee + " SVC";
            _config.FeeRate = FeeRateValue();
        }

        private string ResolveFeeRecipient()
        {
            try
            {
                string coinbase = Engine.QueryTipCoinbase(EffectiveConfig());
                if (!string.IsNullOrEmpty(coinbase)) return coinbase;
            }
            catch { }
            return _key != null ? _key.Address : "";
        }

        private void RefreshStatusLabels()
        {
            _statusTor.Text = "Tor: " + (_config.UseTor ? _config.TorProxy : "aus");
            _statusNode.Text = "Node: " + _config.Node;
        }
    }
}
