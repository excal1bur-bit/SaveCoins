using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Drawing;
using System.Globalization;
using System.Windows.Forms;
using SaveCoins.Core;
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

        public PromptForm(string title, string label, string defaultValue)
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
                       "Signatur-Index (nächster): " + key.Index + " von " + Engine.LeafCount;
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
        private TextBox _previewBox;
        private Label _broadcastLabel;
        private Button _broadcastButton;

        private TextBox _receiveBox;
        private NumericUpDown _demoAmount;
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

            _config = Engine.LoadConfig();

            BuildTopBar();
            BuildTabs();
            BuildStatusStrip();
            WireWorkers();

            Load += delegate { LoadWallets(); RefreshAll(); };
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
                    try
                    {
                        _key = Engine.LoadWallet(_walletCombo.SelectedItem.ToString());
                        _config.LastWallet = _key.Name;
                        Engine.SaveConfig(_config);
                        RefreshAll();
                    }
                    catch (Exception ex)
                    {
                        MessageBox.Show(this, ex.Message, "Wallet", MessageBoxButtons.OK, MessageBoxIcon.Error);
                    }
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

        private void BuildTabs()
        {
            TabControl tabs = new TabControl();
            tabs.Location = new Point(12, 55);
            tabs.Size = new Size(876, 495);
            Controls.Add(tabs);

            tabs.TabPages.Add(BuildOverviewTab());
            tabs.TabPages.Add(BuildSendTab());
            tabs.TabPages.Add(BuildReceiveTab());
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
            _amount.Minimum = 1;
            _amount.Maximum = 1000000000;
            page.Controls.Add(_amount);
            page.Controls.Add(MakeLabel("Gebühr: 0 SVC (Prototyp)", 350, 140, 350));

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
            demo.Text = "Nur Demo – lokale Gutschrift simulieren";
            demo.Location = new Point(20, 170);
            demo.Size = new Size(500, 130);
            page.Controls.Add(demo);

            demo.Controls.Add(MakeLabel("Betrag:", 20, 30, 70));
            _demoAmount = new NumericUpDown();
            _demoAmount.Location = new Point(95, 25);
            _demoAmount.Size = new Size(150, 28);
            _demoAmount.Minimum = 1;
            _demoAmount.Maximum = 1000000000;
            _demoAmount.Value = 10;
            demo.Controls.Add(_demoAmount);

            Button credit = new Button();
            credit.Text = "Gutschrift simulieren";
            credit.Location = new Point(20, 75);
            credit.Size = new Size(200, 34);
            credit.Click += delegate
            {
                try
                {
                    if (_key == null) return;
                    Engine.Credit(_key.Address, (long)_demoAmount.Value, "");
                    Engine.AppendHistory("DEMO", "Gutschrift " + _demoAmount.Value + " SVC");
                    RefreshAll();
                    MessageBox.Show(this, "Demo-Gutschrift verbucht.", "SaveCoins", MessageBoxButtons.OK, MessageBoxIcon.Information);
                }
                catch (Exception ex)
                {
                    MessageBox.Show(this, ex.Message, "Fehler", MessageBoxButtons.OK, MessageBoxIcon.Error);
                }
            };
            demo.Controls.Add(credit);

            Label demoWarning = MakeLabel("Keine echte Blockchain: dieser Ledger liegt nur lokal im Projektverzeichnis.", 545, 185, 285);
            demoWarning.ForeColor = Color.DarkRed;
            page.Controls.Add(demoWarning);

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
                    if (_key.Index >= Engine.LeafCount)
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

            Label info = new Label();
            info.Text = "Für .onion-Nodes wird unabhängig von der Checkbox immer Tor verwendet.\n" +
                        "Der RPC-Port des Nodes sollte als authentifizierter Hidden Service betrieben werden.\n" +
                        "Tor verbirgt die IP-Adresse, aber nicht Beträge oder Zeitstempel.";
            info.Location = new Point(20, 225);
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
                e.Result = Engine.QueryNode(_config);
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
                e.Result = Engine.Broadcast(_draft.FilePath, _config);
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
                    if (ok) RefreshHistory();
                }
            };

            _claimWorker.DoWork += delegate(object sender, DoWorkEventArgs e)
            {
                long total;
                int rejected;
                int claimed = Engine.ClaimRewards(_config, _key.Address, out total, out rejected);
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
                if (_key.Index >= Engine.LeafCount)
                {
                    MessageBox.Show(this, "Keine Signaturplätze mehr. Bitte ein neues Wallet anlegen.", "SaveCoins", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                    return;
                }

                _draft = Engine.CreateTransaction(_key, recipient, (long)_amount.Value);
                _previewBox.Text =
                    "TXID        : " + _draft.TxId + Environment.NewLine +
                    "Von         : " + _draft.From + Environment.NewLine +
                    "An          : " + _draft.To + Environment.NewLine +
                    "Betrag      : " + _draft.Amount + " SVC" + Environment.NewLine +
                    "Signatur#   : " + _draft.SignatureIndex + " von " + Engine.LeafCount + Environment.NewLine +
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
            int remaining = Engine.LeafCount - _key.Index;
            _signatureBar.Value = _key.Index;
            _signatureLabel.Text = "Verbraucht: " + _key.Index + " / " + Engine.LeafCount +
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

        private void RefreshStatusLabels()
        {
            _statusTor.Text = "Tor: " + (_config.UseTor ? _config.TorProxy : "aus");
            _statusNode.Text = "Node: " + _config.Node;
        }
    }
}
